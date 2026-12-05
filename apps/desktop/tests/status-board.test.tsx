// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { openUrl } from '@tauri-apps/plugin-opener';
import { workflow } from '../src/api';
import { ThreadTitles } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import { NavigationContext, type Navigation, type NavigationEntry } from '../src/navigation';
import {
  StatusBoard,
  forgetStatusActivity,
  heldStatusRows,
  liveStatusRows,
  peakStatusRows,
  useStatusUnreachable,
} from '../src/StatusBoard';
import { NeedsShown } from '../src/NeedsYou';
import { RecordPane } from '../src/RecordPane';
import { localTimestamp } from '../src/Timestamp';
import { rowsStore } from '../src/rows';
import {
  defaultConfig,
  type ActivityCursor,
  type ActivityEvent,
  type ActivityPart,
  type NeedsHuman,
  type StatusActivity,
  type StatusStats,
  type Thread,
  type ThreadDetails,
} from '../src/types';

const { listeners, unlisten } = vi.hoisted(() => ({
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
  unlisten: vi.fn(),
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name, listener) => {
    listeners.set(name, listener);
    return () => {
      listeners.delete(name);
      unlisten(name);
    };
  }),
}));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock('../src/api', () => ({ workflow: vi.fn() }));
// A smaller cap, so that each case that pages to it reads a fifth of the
// rows: twenty pages of 100, above every history the other cases hold, so
// that "a few pages past the cap" keeps its meaning below.
// tests/status-board-cap.test.tsx pages to the real one.
const { CAP } = vi.hoisted(() => ({ CAP: 2_000 }));
vi.mock('../src/statusBoardCap', () => ({ CAP }));
vi.mock('../src/PlanList', () => ({ PlanList: () => null }));
vi.mock('../src/planStore', () => ({
  usePlanIndex: () => ({ index: undefined, error: '', retry: () => {} }),
  usePlans: () => ({ plan: () => ({ error: '', offline: false }), retry: () => {} }),
}));
const stats: StatusStats = {
  threads: { running: 7, waiting: 3, idle: 11, failed: 2 },
  warpsActive: 4,
  prs: { open: 9, green: 6, awaitingApproval: 5 },
  questionsPending: 13,
  workersSpawnedToday: 12,
  prsMergedToday: 8,
};
const pr = (
  number: number,
  patch: Partial<NonNullable<StatusStats['details']>['prs'][number]> = {},
): NonNullable<StatusStats['details']>['prs'][number] => ({
  id: `pr-${number}`,
  threadId: 'owner',
  owner: { id: 'owner', title: 'Release validation' },
  title: `Change ${number}`,
  number,
  url: `https://github.com/owner/repo/pull/${number}`,
  state: 'OPEN',
  isDraft: false,
  headRefName: 'work',
  headRefOid: 'abc',
  baseRefName: 'main',
  checks: 'passed',
  checkDetails: [{ name: 'Tests', state: 'passed', link: '' }],
  reviewDecision: 'APPROVED',
  mergeable: 'MERGEABLE',
  mergeStateStatus: 'CLEAN',
  readyToMerge: true,
  green: true,
  lastCheckedAt: new Date().toISOString(),
  error: null,
  mergedAt: null,
  ...patch,
});
const event = (index: number, patch: Partial<ActivityEvent> = {}): ActivityEvent => ({
  id: `journal:${10000 - index}`,
  at: new Date(Date.UTC(2026, 9, 20, 12, 0, 0) - index * 1000).toISOString(),
  cursor: {
    at: new Date(Date.UTC(2026, 9, 20, 12, 0, 0) - index * 1000).toISOString(),
    source: 0,
    id: 10000 - index,
  },
  kind: 'created',
  actorThread: { id: 'actor', title: 'Original title' },
  recordThreadId: 'record-owner',
  parts: [
    { kind: 'thread', id: 'actor', label: 'Actor', title: 'Original title' },
    { kind: 'text', label: 'created' },
    { kind: 'thread', id: 'record-owner', label: 'Created thread' },
  ],
  sourceText: `Source record ${index}`,
  ...patch,
});
const page = (
  events: ActivityEvent[],
  before: StatusActivity['before'] = null,
): StatusActivity => ({ events, before, stats });
const cursor = { at: '2026-10-20T11:58:00Z', source: 0, id: 9901 };
const actor: ActivityPart = { kind: 'thread', id: 'actor', label: 'Actor', title: 'Actor title' };
const threadObject: ActivityPart = { kind: 'thread', id: 'child', label: 'Worker' };
const warpObject: ActivityPart = {
  kind: 'warp',
  id: 'warp-id',
  label: 'Release',
  warp: { id: 'warp-id', name: 'Release', color: 5 },
};
const prObject: ActivityPart = {
  kind: 'pr',
  id: 'pr-id',
  label: '#45',
  title: 'Improve status board',
  url: 'https://github.com/owner/repo/pull/45',
};
const presentations: Record<ActivityEvent['kind'], ActivityPart[]> = {
  created: [actor, { kind: 'text', label: 'created' }, threadObject],
  spawn: [
    actor,
    { kind: 'text', label: 'spawned' },
    threadObject,
    { kind: 'text', label: 'in' },
    warpObject,
  ],
  move: [
    actor,
    { kind: 'text', label: 'moved' },
    threadObject,
    { kind: 'text', label: 'to' },
    warpObject,
  ],
  dissolve: [
    actor,
    { kind: 'text', label: 'dissolved' },
    { kind: 'text', id: 'warp-id', label: 'Release' },
    { kind: 'text', label: '(3 threads, 2 retired)' },
  ],
  retire: [actor, { kind: 'text', label: 'retired' }, threadObject],
  pr_open: [actor, { kind: 'text', label: 'opened' }, prObject],
  pr_merge: [actor, { kind: 'text', label: 'merged' }, prObject],
  question: [
    actor,
    { kind: 'text', label: 'asked' },
    {
      kind: 'text',
      target: 'question',
      id: 'question-id',
      threadId: 'child',
      itemId: 'question-item',
      label: 'Which target?',
    },
  ],
  reply: [
    actor,
    { kind: 'text', label: 'replied' },
    {
      kind: 'text',
      target: 'reply',
      id: 'reply-item',
      threadId: 'child',
      itemId: 'reply-item',
      label: 'Shipped the fan-out.',
    },
  ],
  resolved: [
    actor,
    { kind: 'text', label: 'resolved' },
    {
      kind: 'text',
      target: 'record',
      id: 'need-id',
      threadId: 'child',
      label: 'Review change',
    },
    prObject,
  ],
  milestone: [
    actor,
    { kind: 'text', label: 'recorded' },
    {
      kind: 'text',
      target: 'milestone',
      id: 'result-id',
      threadId: 'child',
      label: 'Built status board',
    },
  ],
  commit: [
    actor,
    { kind: 'text', label: 'committed' },
    {
      kind: 'text',
      target: 'record',
      id: 'commit-id',
      threadId: 'child',
      label: 'a1b2c3d4 Fan out the board',
    },
  ],
  head: [
    actor,
    { kind: 'text', label: 'pushed' },
    {
      kind: 'text',
      target: 'record',
      id: 'head-id',
      threadId: 'child',
      label: 'work at a1b2c3d4',
    },
  ],
  worktree: [
    actor,
    { kind: 'text', label: 'checked out' },
    { kind: 'text', target: 'record', id: 'worktree-id', threadId: 'child', label: 'work' },
  ],
  merge: [actor, { kind: 'text', label: 'queued' }, prObject],
};
const presentedEvents = Object.entries(presentations).map(([kind, parts], index) =>
  event(index, { parts, kind: kind as ActivityEvent['kind'], recordThreadId: 'child' }),
);
let container: HTMLDivElement;
let root: Root;
const openThread = vi.fn();
const openEvent = vi.fn();
const openWarp = vi.fn();
const openMilestone = vi.fn();
const fail = vi.fn();
const resizeCallbacks = new Set<() => void>();
const topObservers = new Set<(entries: { isIntersecting: boolean }[]) => void>();
const needsHeightKey = 'river-pilot-status-needs-height';
/** What the Needs-you content measures in each test; taller than any split by default. */
let needsContentHeight = 1000;

beforeEach(() => {
  forgetStatusActivity();
  resizeCallbacks.clear();
  needsContentHeight = 1000;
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
      callback: () => void;
      constructor(callback: () => void) {
        this.callback = callback;
      }
      observe() {
        resizeCallbacks.add(this.callback);
      }
      disconnect() {
        resizeCallbacks.delete(this.callback);
      }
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
    return this.classList.contains('status-needs-content') ? needsContentHeight : 0;
  });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
    this: HTMLElement,
  ) {
    if (this.classList.contains('status-board')) return new DOMRect(0, 0, 400, 900);
    if (this.classList.contains('status-split')) return new DOMRect(0, 60, 400, this.clientHeight);
    if (this.classList.contains('status-resizer')) return new DOMRect(0, 0, 400, 14);
    return new DOMRect();
  });
  listeners.clear();
  vi.clearAllMocks();
  vi.mocked(workflow).mockReset().mockResolvedValue(page([]));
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
const render = (
  props: {
    needs?: NeedsHuman[];
    threads?: Thread[];
    active?: boolean;
    focusEvent?: ActivityEvent;
    page?: boolean;
  } = {},
) =>
  act(async () =>
    root.render(
      <ThreadTitles.Provider value={{ actor: 'Renamed actor', child: 'Worker' }}>
        <StatusBoard
          needs={[]}
          threads={[]}
          warps={[]}
          openThread={openThread}
          filesOf={() => ({ host: null, openDocument: vi.fn() })}
          openEvent={openEvent}
          openWarp={openWarp}
          openMilestone={openMilestone}
          fail={fail}
          {...props}
        />
      </ThreadTitles.Provider>,
    ),
  );

it('reports the cards it draws as shown while it is the open tab, and none while hidden', async () => {
  const reports: (readonly string[])[] = [];
  const need = {
    id: 'pr_approval:a',
    kind: 'pr_approval',
    dismissed: false,
    version: 'v1',
    title: 'Merge?',
    url: 'thread:a',
    threadId: 'a',
    threadTitle: 'A',
    since: '2026-11-24T08:00:00Z',
  } as NeedsHuman;
  const draw = (active: boolean) =>
    act(async () =>
      root.render(
        <NeedsShown value={(_, keys) => reports.push(keys)}>
          <StatusBoard
            needs={[need]}
            threads={[]}
            warps={[]}
            active={active}
            openThread={openThread}
            filesOf={() => ({ host: null, openDocument: vi.fn() })}
            openEvent={openEvent}
            openWarp={openWarp}
            openMilestone={openMilestone}
            fail={fail}
          />
        </NeedsShown>,
      ),
    );
  await draw(true);
  expect(reports.at(-1)).toEqual(['pr_approval:a@v1']);
  // Folded, the section draws no cards.
  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('.needs-human button[aria-expanded="true"]')!
      .click(),
  );
  expect(reports.at(-1)).toEqual([]);
  await draw(false);
  expect(reports.at(-1)).toEqual([]);
});

it('reports no cards as the Overview, which draws totals instead', async () => {
  const reports: (readonly string[])[] = [];
  await act(async () =>
    root.render(
      <NeedsShown value={(_, keys) => reports.push(keys)}>
        <StatusBoard
          page
          needs={[
            {
              id: 'question:a',
              kind: 'question',
              dismissed: false,
              version: 'v1',
              title: 'Which?',
              url: 'thread:a',
              threadId: 'a',
              threadTitle: 'A',
              since: '2026-11-24T08:00:00Z',
            } as NeedsHuman,
          ]}
          threads={[]}
          warps={[]}
          openThread={openThread}
          openEvent={openEvent}
          openWarp={openWarp}
          openMilestone={openMilestone}
          fail={fail}
        />
      </NeedsShown>,
    ),
  );
  expect(reports.flat()).toEqual([]);
});

const click = (selector: string) =>
  act(async () => container.querySelector<HTMLButtonElement>(selector)!.click());
const rows = () => [...container.querySelectorAll<HTMLElement>('[data-status-id]')];
const emit = (name: string, payload: unknown = '') => listeners.get(name)?.({ payload });
let seq = 0;
/** A row of `tbl` changed in the daemon's log. */
const row = (tbl: string) =>
  rowsStore.apply({
    entries: [
      {
        tbl,
        key: tbl === 'items' ? JSON.stringify(['thread', `item-${++seq}`]) : `${tbl}-${++seq}`,
        thread: 'thread',
        seq,
        row: { body: { id: `${tbl}-${seq}`, threadId: 'thread', kind: 'assistant' } },
      },
    ],
    through: seq,
  });
const tick = async () => act(async () => vi.advanceTimersByTimeAsync(121));
const history = () => container.querySelector<HTMLDivElement>('.status-history')!;
const separator = () => container.querySelector<HTMLDivElement>('[role="separator"]')!;
const scrollTo = (top: number) =>
  act(async () => {
    history().scrollTop = top;
    history().dispatchEvent(new Event('scroll'));
  });
/** The top of the list comes into view, or leaves it. */
const topVisible = (visible: boolean) =>
  act(async () => {
    for (const observe of topObservers) observe([{ isIntersecting: visible }]);
  });
const more = () => rows()[0]?.getAttribute('aria-setsize') === '-1';
const key = (key: string, target: Element = document.activeElement!) =>
  act(async () =>
    target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true })),
  );
const pointer = (type: string, clientY: number, button = 0) =>
  act(async () =>
    separator().dispatchEvent(
      new PointerEvent(type, { clientY, button, pointerId: 7, bubbles: true, cancelable: true }),
    ),
  );

it('lists a declared PR that is not ready beside a ready one and opens named failing checks', async () => {
  const ready = pr(72);
  const blocked = pr(73, {
    readyToMerge: false,
    green: false,
    checks: 'failed',
    reviewDecision: 'REVIEW_REQUIRED',
    checkDetails: [
      {
        name: 'Native tests',
        state: 'failed',
        link: 'https://github.com/owner/repo/actions/runs/1',
      },
      { name: 'Lint', state: 'failed', link: 'https://github.com/owner/repo/actions/runs/2' },
      { name: 'Build', state: 'pending', link: 'https://github.com/owner/repo/actions/runs/3' },
    ],
  });
  const report = {
    ...page([]),
    stats: { ...stats, details: { prs: [ready, blocked], waiting: [], running: [] } },
  };
  vi.mocked(workflow).mockResolvedValue(report);
  const readyNeed: NeedsHuman = {
    id: 'merge',
    kind: 'pr_approval',
    threadId: 'owner',
    threadTitle: ready.owner.title,
    title: ready.title,
    url: ready.url,
    since: '',
    version: 'v1',
    dismissed: false,
    pr: ready,
  };
  await render({
    needs: [readyNeed, { ...readyNeed, id: 'not-ready', url: blocked.url, pr: blocked }],
  });
  expect(container.querySelectorAll('.needs-human [data-need-id]')).toHaveLength(2);
  expect(container.querySelector('.needs-human')?.textContent).toContain(
    '0 failed · 0 pending · approved · mergeable · awaiting your merge',
  );
  expect(container.querySelectorAll('.status-needs .pr-merge-state')).toHaveLength(2);
  expect(
    container.querySelector('[data-need-id="not-ready"] .pr-merge-state.blocked'),
  ).not.toBeNull();

  const questionNeed: NeedsHuman = {
    ...readyNeed,
    id: 'human-blocker',
    kind: 'decision',
    url: blocked.url,
    pr: blocked,
    blockedOn: 'Access to the required signing key is missing.',
    question: {
      id: 'human-question',
      threadId: 'owner',
      kind: 'question',
      state: 'pending',
      text: 'Which signing key should I use?',
      request: {
        id: 'human-question',
        question: true,
        blocking: false,
        questions: [
          {
            id: 'q1',
            question: 'Which signing key should I use?',
            options: ['Team key', 'New key'],
          },
        ],
      },
    },
  };
  await render({ needs: [readyNeed, questionNeed] });
  expect(container.querySelector('.need-why')?.textContent).toBe(
    `needs you: ${questionNeed.blockedOn}`,
  );
  const blockers = container.querySelector('.need-question .pr-merge-state')!;
  expect(
    [...blockers.querySelectorAll('.pr-status-token')]
      .map((token) => token.textContent)
      .join(' · '),
  ).toBe('2 failing · 1 pending · review required');
  const failedToken = blockers.querySelector('.pr-status-token.failed')!;
  expect(failedToken.nextElementSibling?.id).toBe(failedToken.getAttribute('aria-describedby'));
  expect(failedToken.nextElementSibling?.nextElementSibling).toBe(
    blockers.querySelector('.pr-status-token.pending'),
  );
  await act(async () => blockers.querySelector<HTMLAnchorElement>('a.pr-status-token')!.click());
  expect(openUrl).toHaveBeenLastCalledWith(`${blocked.url}/checks`);
  await act(async () => blockers.querySelector<HTMLAnchorElement>('.pr-check-link')!.click());
  expect(openUrl).toHaveBeenLastCalledWith(blocked.checkDetails![0].link);
  expect(container.querySelector('.need-question .question-card')).not.toBeNull();
});

it('does not invent a review requirement or approval when GitHub requires no review', async () => {
  const ready = pr(72, { reviewDecision: '' });
  const blocked = pr(73, { reviewDecision: '', readyToMerge: false, checks: 'pending' });
  vi.mocked(workflow).mockResolvedValue({
    ...page([]),
    stats: { ...stats, details: { prs: [ready, blocked], waiting: [], running: [] } },
  });
  await render({
    needs: [
      {
        id: 'merge',
        kind: 'pr_approval',
        threadId: 'owner',
        threadTitle: ready.owner.title,
        title: ready.title,
        url: ready.url,
        since: '',
        version: 'v1',
        dismissed: false,
        pr: ready,
      },
    ],
  });
  expect(container.querySelector('.needs-human .pr-merge-state')?.textContent).toContain(
    'no review required',
  );
  expect(container.querySelector('.needs-human .pr-merge-state')?.textContent).not.toContain(
    'approved',
  );
  expect(container.querySelectorAll('.status-needs .pr-merge-state')).toHaveLength(1);
});

it('keeps every unconfirmed PR state out of Needs you', async () => {
  const prs = [
    pr(1, { readyToMerge: false, checks: 'pending' }),
    pr(2, { readyToMerge: false, mergeable: 'CONFLICTING', mergeStateStatus: 'DIRTY' }),
    pr(3, { readyToMerge: false, reviewDecision: 'CHANGES_REQUESTED' }),
    pr(4, { readyToMerge: false, error: 'Forge unavailable' }),
    pr(5, { readyToMerge: undefined }),
    pr(6, { readyToMerge: false, unresolvedReviews: 2 }),
    pr(7, { readyToMerge: false, state: 'MERGED' }),
  ];
  vi.mocked(workflow).mockResolvedValue({
    ...page([]),
    stats: { ...stats, details: { prs, waiting: [], running: [] } },
  });
  await render();
  const pane = container.querySelector('.status-needs')!;
  expect(pane.querySelector('[data-need-id]')).toBeNull();
  expect(pane.querySelector('.pr-merge-state')).toBeNull();
  expect(pane.querySelector('.needs-empty')?.textContent).toBe('Nothing needs you.');
  for (const { title } of prs) expect(pane.textContent).not.toContain(title);
});

it('shows the empty state when only dismissed legacy decisions remain', async () => {
  const legacy: NeedsHuman = {
    id: 'old-decision',
    kind: 'decision',
    legacy: true,
    dismissed: false,
    version: 'v1',
    title: 'Old parked decision',
    threadId: 'actor',
    threadTitle: 'Original title',
    url: 'thread:actor',
    since: '2026-10-20T12:00:00Z',
  };
  await render({ needs: [legacy] });
  expect(container.querySelector('[aria-label="Legacy decisions"]')).not.toBeNull();
  await render({ needs: [{ ...legacy, dismissed: true }] });
  const section = container.querySelector('.status-needs-content > .needs-human')!;
  expect(section.querySelector('h2 .section-toggle')?.textContent).toContain('Needs you');
  expect(section.querySelector('.count')?.textContent).toBe('0');
  expect(section.querySelector('h2 + .needs-empty')?.textContent).toBe('Nothing needs you.');
  expect(section.querySelector('[data-need-id]')).toBeNull();
});

it('leaves Needs you to the Inbox when it is the Overview page, and keeps the rest', async () => {
  const decision: NeedsHuman = {
    id: 'decision',
    kind: 'decision',
    dismissed: false,
    version: 'v1',
    title: 'Pick a station',
    threadId: 'actor',
    threadTitle: 'Original title',
    url: 'thread:actor',
    since: '2026-10-20T12:00:00Z',
  };
  await render({ needs: [decision] });
  expect(container.querySelector('.status-needs [data-need-id]')).not.toBeNull();
  expect(container.querySelector('.status-resizer')).not.toBeNull();
  await render({ needs: [decision], page: true });
  expect(container.querySelector('[data-need-id]')).toBeNull();
  expect(container.querySelector('.status-resizer')).toBeNull();
  expect(container.querySelector('.status-stats')).toBeNull();
  expect(container.querySelector('.overview-cards')).not.toBeNull();
  expect(container.querySelector('.overview-threads')).not.toBeNull();
  expect(container.querySelector('.hosts-block')).not.toBeNull();
  expect(container.querySelector('.status-history')).not.toBeNull();
});

it("takes the Overview page's pull request total from the status page and opens its pages from the cards", async () => {
  const location = { thread: 'actor', destination: 'overview' as const };
  const navigate = vi.fn();
  const history = {
    navigate,
    getState: () => ({ current: { location } }),
  } as unknown as Navigation;
  vi.mocked(workflow).mockResolvedValue(page([]));
  await act(async () =>
    root.render(
      <NavigationContext value={{ history, entry: { location } as NavigationEntry }}>
        <StatusBoard
          page
          needs={[]}
          threads={[]}
          warps={[]}
          openThread={openThread}
          openEvent={openEvent}
          openWarp={openWarp}
          openMilestone={openMilestone}
          fail={fail}
        />
      </NavigationContext>,
    ),
  );
  expect(container.querySelector('[data-stat="prs-open"] strong')!.textContent).toBe(
    String(stats.prs.open),
  );
  await click('[data-stat="prs-open"]');
  await click('[data-stat="needs-you"]');
  expect(navigate.mock.calls.map(([to]) => to)).toEqual([
    { thread: 'actor', destination: 'prs' },
    { thread: 'actor', destination: 'inbox' },
  ]);
});

it('renders exactly five ordered stats, counting a thread with a pending blocking question as Waiting', async () => {
  await render();
  const values = () =>
    [...container.querySelectorAll('.status-stats .status-stat-value')].map((value) =>
      Number(value.textContent),
    );
  expect(values()).toEqual([9, 6, 0, 0, 0]);
  expect(
    [...container.querySelectorAll('.status-stats .status-stat-label')].map(
      (label) => label.textContent,
    ),
  ).toEqual(['Open', 'Green', 'Waiting', 'Running', 'Idle']);
  expect(container.textContent).toContain('Nothing needs you.');
  expect(container.textContent).toContain('No activity yet.');
  const need = (threadId: string, kind: NeedsHuman['kind']): NeedsHuman => ({
    id: `${kind}-${threadId}`,
    kind,
    dismissed: false,
    version: '1',
    threadId,
    threadTitle: threadId,
    title: 'Choose a target',
    url: `thread:${threadId}`,
    since: '2026-10-20T12:00:00Z',
    itemId: `pending-${threadId}`,
  });
  await render({
    threads: [
      { id: 'stopped', status: 'waiting', placement: 'active' },
      { id: 'asking', status: 'running', placement: 'active' },
      { id: 'asked', status: 'idle', placement: 'active' },
      { id: 'deciding', status: 'idle', placement: 'active' },
      { id: 'archived', status: 'idle', placement: 'retired' },
    ] as Thread[],
    needs: [
      need('asking', 'question'),
      need('asked', 'question'),
      need('archived', 'question'),
      need('deciding', 'decision'),
    ],
  });
  expect(values()).toEqual([9, 6, 3, 1, 2]);
  expect(container.querySelector('.needs-human [data-need-id="question-asking"]')).not.toBeNull();
});

it('refreshes resolved history when PR-backed needs are republished', async () => {
  vi.useFakeTimers();
  await render();
  const resolved = event(0, {
    kind: 'resolved',
    parts: presentations.resolved,
  });
  vi.mocked(workflow).mockResolvedValue(page([resolved]));
  emit('river-pilot-needs-human', []);
  await tick();
  expect(container.querySelector('[data-status-kind="resolved"]')).not.toBeNull();
  expect(container.querySelector('.status-verb')?.textContent).toBe(resolved.parts[1].label);
  expect(fail).not.toHaveBeenCalled();
});

it("refreshes a peer thread's PRs when its host reports a change, without the PR index", async () => {
  vi.useFakeTimers();
  await render();
  const merged = event(0, { kind: 'resolved', parts: presentations.resolved });
  vi.mocked(workflow)
    .mockClear()
    .mockResolvedValue(page([merged]));
  await act(async () => rowsStore.peer({ threadId: 'vm-thread', changed: true }));
  await tick();
  const operations = vi.mocked(workflow).mock.calls.map(([, operation]) => operation);
  expect(operations).toContain('status_activity');
  expect(operations).not.toContain('pr_index');
  expect(container.querySelector('[data-status-kind="resolved"]')).not.toBeNull();
});

it('orders history oldest first and opens chip and plain-text targets', async () => {
  const target = event(0, {
    kind: 'spawn',
    itemId: 'origin',
    parts: [
      actor,
      { kind: 'text', label: 'spawned' },
      { ...threadObject, itemId: 'child-item' },
      warpObject,
      prObject,
      { kind: 'text', target: 'milestone', id: 'result-id', label: 'Built it', threadId: 'child' },
      {
        kind: 'text',
        target: 'question',
        id: 'question-id',
        label: 'Question',
        threadId: 'actor',
        itemId: 'question-item',
      },
    ],
  });
  vi.mocked(workflow).mockResolvedValue(page([target, event(1)]));
  await render();
  expect(rows().map((row) => row.dataset.statusKind)).toEqual(['created', 'spawn']);
  expect(rows()[1].textContent).toContain('@Actor');
  expect(rows()[1].textContent).toContain('@Worker');
  await click('[data-link-kind="thread"][data-link-id="actor"]');
  expect(openThread).toHaveBeenCalledWith('actor');
  await click('[data-link-kind="thread"][data-link-id="child"]');
  expect(openThread).toHaveBeenLastCalledWith('child', 'child-item');
  await click('[data-link-kind="warp"]');
  expect(openWarp).toHaveBeenCalledWith('warp-id');
  await click('[data-link-kind="pr"]');
  expect(openUrl).toHaveBeenCalledWith('https://github.com/owner/repo/pull/45');
  await click('[data-link-kind="milestone"]');
  expect(openMilestone).toHaveBeenCalledWith('child', 'result-id');
  await click('[data-link-kind="question"]');
  expect(openThread).toHaveBeenLastCalledWith('actor', 'question-item');
  expect(fail).not.toHaveBeenCalled();
});

it.each(presentedEvents)('labels a focused $kind record', async (activity) => {
  vi.mocked(workflow).mockResolvedValue(page([activity]));
  await render({ focusEvent: activity });
  const label = container.querySelector('.status-record-heading strong')?.textContent;
  expect(label).toBeTruthy();
  expect(label).not.toBe('undefined');
});

it.each(presentedEvents)(
  'renders $kind as actor, verb, object with only thread, PR and warp chips',
  async (activity) => {
    vi.mocked(workflow).mockResolvedValue(page([activity]));
    await render();
    const row = rows()[0];
    const sentence = row.querySelector<HTMLElement>('.status-sentence')!;
    const verb = sentence.querySelector<HTMLElement>('.status-verb')!;
    expect(sentence.children[0].matches('.message-reference[data-link-id="actor"]')).toBe(true);
    expect(sentence.children[1]).toBe(verb);
    expect(verb.textContent?.trim()).toBe(activity.parts[1].label);
    expect(verb.classList.contains(`status-verb-${activity.kind}`)).toBe(true);
    expect(verb.children).toHaveLength(0);
    const object = sentence.children[2] as HTMLElement;
    expect(object.dataset.linkId).toBe(activity.parts[2].id);
    expect(row.querySelectorAll(`[data-link-id="${activity.parts[2].id}"]`)).toHaveLength(1);
    expect([...row.querySelectorAll('[class*="status-verb-"]')]).toEqual([verb]);
    expect(sentence.children).toHaveLength(activity.parts.length);
    for (const [index, value] of activity.parts.entries()) {
      const rendered = sentence.children[index];
      expect(rendered.textContent).toBe(
        value.kind === 'thread' ? `@${value.title ?? value.label}` : value.label,
      );
      expect(rendered.classList.contains('message-reference')).toBe(value.kind !== 'text');
      expect(rendered.getAttribute('title')).toBe(
        value.kind === 'thread' ? null : (value.title ?? value.label),
      );
    }
    if (activity.kind === 'spawn' || activity.kind === 'move') {
      expect(sentence.children[3].textContent).toBe(activity.kind === 'spawn' ? 'in' : 'to');
      expect(sentence.children[4].getAttribute('data-link-id')).toBe('warp-id');
    }
  },
);

it('renders per-thread warp cues and unique full-title tooltips without a history rail', async () => {
  const warp = { id: 'release', name: 'Release engineering', color: 3 };
  const activity = event(0, {
    parts: [
      { ...actor, status: 'running', warp },
      { kind: 'text', label: 'spawned' },
      { ...threadObject, status: 'idle' },
    ],
  });
  vi.mocked(workflow).mockResolvedValue(page([activity]));
  await render({ focusEvent: activity });
  const chips = [...container.querySelectorAll<HTMLElement>('.status-link-thread')];
  const ids = chips.map((chip) => chip.getAttribute('aria-describedby'));
  expect(new Set(ids).size).toBe(chips.length);
  for (const chip of chips) {
    const warped = chip.dataset.linkId === actor.id;
    expect(chip.classList.contains('status-warp-cue')).toBe(warped);
    expect(chip.style.getPropertyValue('--warp')).toBe(warped ? 'var(--warp-3)' : '');
    expect(chip.hasAttribute('title')).toBe(false);
    const tooltip = document.getElementById(chip.getAttribute('aria-describedby')!)!;
    expect(tooltip.querySelector('strong')?.textContent).toBe(
      warped ? actor.title : threadObject.label,
    );
    expect(tooltip.querySelector('.thread-tooltip-warp')?.textContent).toBe(
      warped ? `Warp: ${warp.name}` : 'no warp',
    );
    expect(
      tooltip
        .querySelector<HTMLElement>('.thread-tooltip-swatch')
        ?.style.getPropertyValue('--warp'),
    ).toBe(warped ? 'var(--warp-3)' : undefined);
    expect(
      tooltip.querySelector('.thread-indicator')?.classList.contains(warped ? 'running' : 'idle'),
    ).toBe(true);
  }
  expect(container.querySelector('.history-rail')).toBeNull();
});

it.each([undefined, '#ff8800'])(
  'uses each warp chip’s own palette or styled accent (%s)',
  async (accent) => {
    const warp = { ...warpObject.warp!, style: { accent } };
    const activity = event(0, {
      kind: 'spawn',
      parts: [
        { ...actor, warp: { id: 'other-warp', name: 'Other', color: 3 } },
        { kind: 'text', label: 'spawned' },
        threadObject,
        { kind: 'text', label: 'in' },
        { ...warpObject, warp },
      ],
    });
    vi.mocked(workflow).mockResolvedValue(page([activity]));
    await render({ focusEvent: activity });
    const chips = container.querySelectorAll<HTMLElement>('.status-link-warp');
    expect(chips).toHaveLength(2);
    for (const chip of chips) {
      expect(chip.classList.contains('status-warp-cue')).toBe(true);
      expect(chip.style.getPropertyValue('--warp')).toBe(accent ?? 'var(--warp-5)');
      expect(chip.textContent).toBe(warpObject.label);
      expect(chip.title).toBe(warpObject.label);
      expect(chip.hasAttribute('aria-describedby')).toBe(false);
    }
    expect(
      container.querySelector<HTMLElement>('.status-link-thread')!.style.getPropertyValue('--warp'),
    ).toBe('var(--warp-3)');
  },
);

it.each([
  ['OPEN', 'open', 'var(--pr-open)'],
  ['MERGED', 'merged', 'var(--pr-merged)'],
  ['CLOSED', 'closed', 'var(--pr-closed)'],
  [undefined, 'unknown', 'var(--muted)'],
] as const)('renders a GitHub glyph for PR state %s with tone %s', async (state, tone, color) => {
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  try {
    const activity = event(0, {
      kind: 'pr_open',
      parts: [actor, { kind: 'text', label: 'opened' }, { ...prObject, state }],
    });
    vi.mocked(workflow).mockResolvedValue(page([activity]));
    await render({ focusEvent: activity });
    const reference = document.createElement('span');
    reference.style.color = color;
    container.append(reference);
    const chips = container.querySelectorAll<HTMLAnchorElement>('.status-link-pr');
    expect(chips).toHaveLength(2);
    for (const chip of chips) {
      const icon = chip.firstElementChild!;
      expect(icon.classList.contains('thread-pr-icon')).toBe(true);
      expect(icon.classList.contains(tone)).toBe(true);
      expect(getComputedStyle(icon).color).toBe(getComputedStyle(reference).color);
      expect(getComputedStyle(icon).position).toBe('absolute');
      expect(getComputedStyle(chip.querySelector('.thread-pr-dot')!).display).toBe('none');
      expect(chip.querySelector('svg[aria-hidden="true"] path')).not.toBeNull();
      expect(chip.lastElementChild?.textContent).toBe(prObject.label);
      expect(chip.textContent).toBe(prObject.label);
      expect(chip.title).toBe(prObject.title);
      expect(chip.href).toBe(prObject.url);
    }
    expect(container.querySelector('.status-link-thread .thread-pr-icon')).toBeNull();
  } finally {
    style.remove();
  }
});

it('keeps actor and object chips neutral under the full stylesheet', async () => {
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  try {
    vi.mocked(workflow).mockResolvedValue(
      page([
        ...presentedEvents,
        event(10, {
          parts: [
            { ...actor, warp: { id: 'warp-id', name: 'Release', color: 3 } },
            ...presentations.spawn.slice(1),
          ],
        }),
      ]),
    );
    await render();
    const reference = document.createElement('span');
    reference.style.color = 'var(--text)';
    reference.style.background = 'var(--panel)';
    reference.style.border = '0';
    container.append(reference);
    const neutral = getComputedStyle(reference);
    for (const row of rows()) {
      expect(row.style.borderLeftColor).toBe('');
      expect(Number.parseFloat(getComputedStyle(row).borderLeftWidth) || 0).toBe(0);
      for (const text of row.querySelectorAll('.status-text:not(.status-verb)')) {
        const actual = getComputedStyle(text);
        expect(actual.maxWidth).toBe('72ch');
        expect(actual.backgroundColor).toBe('rgba(0, 0, 0, 0)');
        expect(actual.textOverflow).toBe('ellipsis');
      }
      const verb = row.querySelector<HTMLElement>('.status-verb')!;
      expect(getComputedStyle(verb).color).not.toBe(neutral.color);
      for (const chip of row.querySelectorAll('.message-reference')) {
        const actual = getComputedStyle(chip);
        expect(actual.color).toBe(neutral.color);
        expect(actual.background).toBe(neutral.background);
        expect(actual.backgroundColor).toBe(neutral.backgroundColor);
        expect(actual.borderTopWidth).toBe('1px');
        expect(actual.borderLeftWidth).toBe(
          chip.classList.contains('status-warp-cue') ? '2px' : '1px',
        );
        expect(actual.paddingLeft).toBe(
          chip.classList.contains('status-warp-cue')
            ? '4px'
            : chip.classList.contains('status-link-pr')
              ? '19px'
              : '5px',
        );
        expect(actual.borderStyle).toBe('solid');
        expect(actual.maxWidth).toBe('28ch');
        expect(actual.height).toBe('20px');
        expect(actual.paddingTop).toBe('2px');
        expect(actual.fontSize).toBe('11px');
      }
    }
  } finally {
    style.remove();
  }
});

it('renders you as plain text and trusts core actor ordering rather than metadata', async () => {
  vi.mocked(workflow).mockResolvedValue(
    page([
      event(0, {
        kind: 'retire',
        actorThread: null,
        actorKind: 'human',
        parts: [{ kind: 'text', label: 'you' }, ...presentations.retire.slice(1)],
      }),
      event(1, { actorThread: null, actorKind: 'unknown' }),
    ]),
  );
  await render();
  const human = rows()[1].querySelector('.status-actor')!;
  expect(human.textContent).toBe('you');
  expect(human.classList.contains('message-reference')).toBe(false);
  expect(rows()[0].querySelector('.status-sentence')?.firstElementChild?.textContent).toBe(
    '@Original title',
  );
});

it('shows full thread titles in chips and their tooltips', async () => {
  const title = 'Chief of Staff — run every project and unblock the team';
  const subject = {
    ...threadObject,
    label: 'Review X',
    title: 'Review X: audit the complete branch',
  };
  vi.mocked(workflow).mockResolvedValue(
    page([
      event(0, {
        actorThread: { id: 'actor', title, label: 'Chief of Staff' },
        parts: [
          { ...actor, label: 'Chief of Staff', title },
          { kind: 'text', label: 'spawned' },
          subject,
          { kind: 'text', label: 'in' },
          warpObject,
        ],
      }),
    ]),
  );
  await render();
  const actorChip = rows()[0].querySelector('[data-link-id="actor"]')!;
  const worker = rows()[0].querySelector('[data-link-id="child"]')!;
  expect(actorChip.textContent).toBe(`@${title}`);
  expect(
    document.getElementById(actorChip.getAttribute('aria-describedby')!)?.querySelector('strong')
      ?.textContent,
  ).toBe(title);
  expect(worker.textContent).toBe(`@${subject.title}`);
  expect(
    document.getElementById(worker.getAttribute('aria-describedby')!)?.querySelector('strong')
      ?.textContent,
  ).toBe(subject.title);
  await click('[data-link-id="actor"]');
  expect(openThread).toHaveBeenCalledWith('actor');
});

it('opens plain-text unwarped destination records without chip styling', async () => {
  const moved = event(-1, {
    recordThreadId: 'child',
    kind: 'move',
    parts: [
      actor,
      { kind: 'text', label: 'moved' },
      threadObject,
      { kind: 'text', label: 'to' },
      {
        kind: 'text',
        target: 'record',
        id: 'unwarped',
        threadId: 'child',
        label: 'Unwarped threads',
      },
    ],
  });
  vi.mocked(workflow).mockResolvedValue(page([moved]));
  await render();
  const sentence = rows()[0].querySelector('.status-sentence')!;
  expect(sentence.firstElementChild?.textContent).toBe(`@${actor.title}`);
  expect(sentence.lastElementChild?.classList.contains('message-reference')).toBe(false);
  expect(sentence.querySelector('.status-verb')?.textContent).toBe('moved');
  expect(sentence.children[3].textContent).toBe('to');
  await click('[data-link-kind="record"][data-link-id="unwarped"]');
  expect(openEvent).toHaveBeenLastCalledWith(moved);
  expect(openThread).not.toHaveBeenCalled();
  expect(fail).not.toHaveBeenCalled();
});

it('focuses the origin record from its object while its actor opens the thread', async () => {
  const origin = event(3, {
    parts: [threadObject, { kind: 'text', label: 'created' }, threadObject],
    journalId: 9997,
    recordThreadId: 'child',
  });
  vi.mocked(workflow).mockResolvedValue(page([origin]));
  await render({ focusEvent: origin });
  const links = rows()[0].querySelectorAll<HTMLButtonElement>('[data-link-id="child"]');
  expect(links).toHaveLength(2);
  await act(async () => links[0].click());
  expect(openThread).toHaveBeenCalledWith('child');
  expect(openEvent).not.toHaveBeenCalled();
  await act(async () => links[1].click());
  expect(openEvent).toHaveBeenCalledWith(origin);
  const record = container.querySelector<HTMLElement>('[data-record-id="journal:9997"]')!;
  expect(record.textContent).toContain(origin.sourceText);
  expect(document.activeElement).toBe(record);
});

it("dates a shown row's time by the current day once the day turns", async () => {
  vi.useFakeTimers();
  const shown = event(0);
  vi.setSystemTime(Date.parse(shown.at) + 3_600_000);
  vi.mocked(workflow).mockResolvedValue(page([shown]));
  await render();
  const title = () =>
    container.querySelector(`[data-status-id="${shown.id}"] time`)?.getAttribute('title');
  const first = title();
  expect(first).toBe(localTimestamp(shown.at));
  vi.setSystemTime(Date.parse(shown.at) + 3_600_000 + 24 * 3_600_000);
  await scrollTo(0);
  expect(title()).toBe(localTimestamp(shown.at));
  expect(title()).not.toBe(first);
});

it('keeps a bounded DOM and navigates virtual rows with arrows, Home, End and Enter', async () => {
  vi.mocked(workflow).mockResolvedValue(
    page(Array.from({ length: 1000 }, (_, index) => event(index))),
  );
  await render();
  expect(rows().length).toBeLessThan(30);
  expect(rows().at(-1)?.dataset.statusId).toBe(event(0).id);
  expect(history().scrollTop).toBe(1000 * 32 - 480);
  expect(rows().every((row) => row.style.height === '32px')).toBe(true);
  await act(async () => rows().at(-1)!.focus());
  await key('ArrowUp');
  expect((document.activeElement as HTMLElement).dataset.statusId).toBe(event(1).id);
  await key('ArrowDown');
  expect((document.activeElement as HTMLElement).dataset.statusId).toBe(event(0).id);
  await key('Home');
  expect((document.activeElement as HTMLElement).dataset.statusId).toBe(event(999).id);
  expect(history().scrollTop).toBe(0);
  await key('ArrowUp');
  expect((document.activeElement as HTMLElement).dataset.statusId).toBe(event(999).id);
  await key('Enter');
  expect(openEvent).toHaveBeenLastCalledWith(event(999));
  await key('End');
  expect((document.activeElement as HTMLElement).dataset.statusId).toBe(event(0).id);
  expect(rows().length).toBeLessThan(30);
  expect(history().scrollTop).toBe(1000 * 32 - 480);
  await key('ArrowDown');
  expect((document.activeElement as HTMLElement).dataset.statusId).toBe(event(0).id);
  const chip = rows().at(-1)!.querySelector<HTMLButtonElement>('button')!;
  await act(async () => chip.focus());
  expect(document.activeElement).toBe(chip);
});

it('keeps an entry row tabbable after mouse scrolling away from the newest event', async () => {
  vi.mocked(workflow).mockResolvedValue(
    page(Array.from({ length: 100 }, (_, index) => event(index))),
  );
  await render();
  const history = container.querySelector<HTMLDivElement>('.status-history')!;
  await act(async () => {
    history.scrollTop = 2000;
    history.dispatchEvent(new Event('scroll'));
  });
  expect(rows().some((row) => row.dataset.statusId === event(0).id)).toBe(false);
  const entry = rows().find((row) => row.tabIndex === 0)!;
  expect(entry).toBeDefined();
  await act(async () => entry.focus());
  expect(document.activeElement).toBe(entry);
});

it.each([cursor, null])(
  'scrolls up to prepend older pages and preserves the anchor with cursor %j',
  async (nextCursor) => {
    const first = Array.from({ length: 100 }, (_, index) => event(index));
    vi.mocked(workflow)
      .mockResolvedValueOnce(page(first, cursor))
      .mockResolvedValue(page([event(99), event(100), event(101), event(102)], nextCursor));
    await render();
    expect(container.querySelector('.status-history-top')).not.toBeNull();
    expect(container.querySelector('button.status-more')).toBeNull();
    expect(container.textContent).not.toContain('Scroll up for older activity');
    expect(workflow).toHaveBeenCalledTimes(1);
    await scrollTo(48);
    expect(workflow).toHaveBeenCalledTimes(1);
    await topVisible(true);
    expect(workflow).toHaveBeenNthCalledWith(2, '', 'status_activity', {
      before: cursor,
      limit: 100,
      hosts: true,
    });
    expect(history().scrollTop).toBe(48 + 3 * 32);
    expect(rows().filter((row) => row.dataset.statusId === event(99).id)).toHaveLength(1);
    const anchor = rows().find((row) => row.dataset.statusId === event(99).id)!;
    expect(Number.parseFloat(anchor.style.top) - history().scrollTop).toBe(-48);
    expect(
      rows()
        .slice(0, 4)
        .map((row) => row.dataset.statusId),
    ).toEqual([102, 101, 100, 99].map((index) => event(index).id));
    expect(more()).toBe(Boolean(nextCursor));
  },
);

it('mounts only the rows it shows, placing the first page and an older page that arrives above', async () => {
  const first = Array.from({ length: 100 }, (_, index) => event(index));
  const older = Array.from({ length: 100 }, (_, index) => event(index + 100));
  vi.mocked(workflow)
    .mockResolvedValueOnce(page(first, cursor))
    .mockResolvedValueOnce(page(older, cursor));
  const delivered: MutationRecord[] = [];
  const observer = new MutationObserver((records) => delivered.push(...records));
  observer.observe(container, { childList: true, subtree: true });
  /** The row nodes mounted and unmounted since the last call. */
  const changes = () => {
    const records = [...delivered.splice(0), ...observer.takeRecords()];
    const of = (nodes: (record: MutationRecord) => NodeList) =>
      records
        .flatMap((record) => [...nodes(record)])
        .filter((node) => node instanceof HTMLElement && node.dataset.statusId !== undefined);
    return {
      mounted: of((record) => record.addedNodes),
      unmounted: of((record) => record.removedNodes),
    };
  };
  await render();
  const placed = changes();
  expect(placed.unmounted).toEqual([]);
  expect(placed.mounted.every((node) => node.isConnected)).toBe(true);
  expect(rows().at(-1)?.dataset.statusId).toBe(event(0).id);
  await scrollTo(0);
  changes();
  const shown = rows();
  await topVisible(true);
  expect(workflow).toHaveBeenCalledTimes(2);
  const paged = changes();
  expect(paged.unmounted).toEqual([]);
  expect(shown.every((node) => node.isConnected)).toBe(true);
  expect(paged.mounted.every((node) => node.isConnected)).toBe(true);
  expect(rows()).toHaveLength(shown.length + paged.mounted.length);
  expect(rows()[0].dataset.statusId).not.toBe(shown[0].dataset.statusId);
  observer.disconnect();
});

it("pages every host's history with the cursor the daemon returned", async () => {
  const first = Array.from({ length: 100 }, (_, index) => event(index));
  const hosts = { mac: cursor, vm: { at: '2026-01-01T00:00:00.000Z', source: 0, id: 7 } };
  vi.mocked(workflow)
    .mockResolvedValueOnce({ ...page(first, cursor), cursor: hosts })
    .mockResolvedValueOnce(page([event(100), event(101)]));
  await render();
  await scrollTo(100);
  await topVisible(true);
  expect(workflow).toHaveBeenLastCalledWith('', 'status_activity', {
    cursor: hosts,
    limit: 100,
    hosts: true,
    paged: true,
  });
});

it('loads older history when the top of the list comes into view, without returning to the bottom', async () => {
  const first = Array.from({ length: 100 }, (_, index) => event(index));
  vi.mocked(workflow)
    .mockResolvedValueOnce(page(first, cursor))
    .mockResolvedValueOnce(page([event(100), event(101)]));
  await render();
  await scrollTo(100);
  expect(workflow).toHaveBeenCalledTimes(1);
  await topVisible(true);
  expect(workflow).toHaveBeenLastCalledWith('', 'status_activity', {
    before: cursor,
    limit: 100,
    hosts: true,
  });
  expect(history().scrollTop).toBe(164);
  expect(more()).toBe(false);
  expect(workflow).toHaveBeenCalledTimes(2);
});

it('pages once the top is in view and the scroll reaches it, not at the observer boundary alone', async () => {
  const first = Array.from({ length: 100 }, (_, index) => event(index));
  vi.mocked(workflow)
    .mockResolvedValueOnce(page(first, cursor))
    .mockResolvedValueOnce(page([event(100)]));
  await render();
  await scrollTo(200);
  await topVisible(true);
  expect(workflow).toHaveBeenCalledTimes(1);
  await scrollTo(0);
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(workflow).toHaveBeenLastCalledWith('', 'status_activity', {
    before: cursor,
    limit: 100,
    hosts: true,
  });
});

it('asks again for a stalled page while the top stays in view, on a timer', async () => {
  vi.useFakeTimers();
  const hosts = { mac: null, vm: cursor };
  vi.mocked(workflow)
    .mockResolvedValueOnce({ ...page([event(1)], cursor), cursor: hosts })
    .mockResolvedValueOnce({ ...page([], cursor), cursor: hosts })
    .mockResolvedValueOnce({ ...page([], cursor), cursor: hosts })
    .mockResolvedValueOnce({ ...page([event(2)], cursor), cursor: hosts })
    .mockResolvedValue({ ...page([], cursor), cursor: hosts });
  await render();
  await topVisible(true);
  expect(workflow).toHaveBeenCalledTimes(2);
  await act(async () => vi.advanceTimersByTimeAsync(9_000));
  expect(workflow).toHaveBeenCalledTimes(2);
  await act(async () => vi.advanceTimersByTimeAsync(1_100));
  expect(workflow).toHaveBeenCalledTimes(3);
  await act(async () => vi.advanceTimersByTimeAsync(10_100));
  expect(rows().map((row) => row.dataset.statusId)).toEqual([event(2).id, event(1).id]);
  expect(workflow).toHaveBeenCalledTimes(5);
  await act(async () => vi.advanceTimersByTimeAsync(5_000));
  await topVisible(false);
  await act(async () => vi.advanceTimersByTimeAsync(30_000));
  expect(workflow).toHaveBeenCalledTimes(5);
  await topVisible(true);
  expect(workflow).toHaveBeenCalledTimes(6);
  await render({ active: false });
  await act(async () => vi.advanceTimersByTimeAsync(30_000));
  expect(workflow).toHaveBeenCalledTimes(6);
});

it('fills a pane taller than its first page on its own, newest row at the bottom', async () => {
  const first = Array.from({ length: 5 }, (_, index) => event(index));
  const older = Array.from({ length: 20 }, (_, index) => event(index + 5));
  vi.mocked(workflow)
    .mockResolvedValueOnce(page(first, cursor))
    .mockResolvedValueOnce(page(older, cursor))
    .mockResolvedValue(page(older, cursor));
  await render();
  expect(rows()[0].style.top).toBe(`${480 - 5 * 32}px`);
  expect(container.textContent).not.toContain('Load older activity');
  await topVisible(true);
  expect(workflow).toHaveBeenNthCalledWith(2, '', 'status_activity', {
    before: cursor,
    limit: 100,
    hosts: true,
  });
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(rows().at(-1)?.dataset.statusId).toBe(event(0).id);
  expect(container.querySelector<HTMLOListElement>('.status-events')!.style.height).toBe(
    `${25 * 32}px`,
  );
  expect(history().scrollTop).toBe(25 * 32 - 480);
  expect(container.querySelector('.status-history-heading [role="status"]')).toBeNull();
  await topVisible(false);
  await scrollTo(0);
  await topVisible(true);
  expect(workflow).toHaveBeenCalledTimes(3);
  expect(more()).toBe(true);
  await topVisible(false);
  await topVisible(true);
  expect(workflow).toHaveBeenCalledTimes(4);
});

it('coalesces live metadata/item changes, ignores token deltas, and keeps the scroll anchor', async () => {
  vi.useFakeTimers();
  const first = Array.from({ length: 100 }, (_, index) => event(index));
  const newest = event(-1);
  vi.mocked(workflow)
    .mockResolvedValueOnce(page(first, cursor))
    .mockResolvedValueOnce({
      ...page([newest, ...first.slice(0, 99)], cursor),
      stats: { ...stats, prs: { ...stats.prs, open: 8 } },
    });
  await render();
  const history = container.querySelector<HTMLDivElement>('.status-history')!;
  await act(async () => {
    history.scrollTop = 400;
    history.dispatchEvent(new Event('scroll'));
  });
  await act(async () => {
    for (let index = 0; index < 30; index++) row('events');
  });
  await tick();
  expect(workflow).toHaveBeenCalledTimes(1);
  await act(async () => {
    for (let index = 0; index < 30; index++) {
      row('journal');
      row('threads');
      row('items');
    }
  });
  await tick();
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(history.scrollTop).toBe(400);
  expect(rows().some((row) => row.dataset.statusId === newest.id)).toBe(false);
  expect(container.querySelector('[data-stat="prs-open"] .status-stat-value')?.textContent).toBe(
    '8',
  );
  expect(more()).toBe(true);
});

it('shows the same running and idle counts in the header and the Hosts table', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 41, synced: true }],
    config: { defaultHost: '', hosts: [{ name: 'vm-ada', workspace: '/home/ada', command: [] }] },
  });
  const threads = [
    { id: 'here', host: 'mac', status: 'running', placement: 'active' },
    { id: 'captain', host: 'vm', status: 'delegating', placement: 'active' },
    { id: 'worker', host: 'vm', status: 'running', placement: 'active' },
  ] as Thread[];
  vi.mocked(workflow).mockResolvedValue({
    ...page([]),
    stats: { ...stats, threads: { ...stats.threads, running: 3, idle: 0 } },
  });
  await render({ threads });
  const header = (stat: string) =>
    container.querySelector(`[data-stat="${stat}"] .status-stat-value`)?.textContent;
  const column = (index: number) =>
    [...container.querySelectorAll('.hosts-block tr[data-host]')]
      .map((row) => Number(row.children[index].textContent))
      .reduce((sum, count) => sum + count, 0);
  expect(header('running')).toBe('2');
  expect(column(2)).toBe(2);
  expect(header('idle')).toBe('1');
  expect(column(3)).toBe(1);
});

it('lists every running thread under Running, including one the daemon files as Waiting', async () => {
  const threads = [
    { id: 'asking', host: 'mac', status: 'running', placement: 'active', title: 'Asking run' },
    { id: 'resting', host: 'mac', status: 'idle', placement: 'active', title: 'Resting' },
  ] as Thread[];
  vi.mocked(workflow).mockResolvedValue({
    ...page([]),
    stats: {
      ...stats,
      threads: { ...stats.threads, running: 0, waiting: 1 },
      details: {
        prs: [],
        waiting: [
          {
            kind: 'thread',
            id: 'asking',
            threadId: 'asking',
            label: 'Asking run',
            warp: { id: 'w', name: 'Release', color: 1 },
          },
        ],
        running: [],
      },
    },
  });
  await render({ threads });
  expect(container.querySelector('[data-stat="running"] .status-stat-value')?.textContent).toBe(
    '1',
  );
  const list = container.querySelector('[data-stat="running"] [role="dialog"]')!.textContent;
  expect(list).toContain('Asking run');
  expect(list).not.toContain('Resting');
  expect(list).not.toContain('No running threads.');
  expect(container.querySelector('[data-stat="running"] .status-warp-cue')).not.toBeNull();
});

it("keeps the last complete totals at full opacity, with an unchanged heading, while a live host's status page is late", async () => {
  vi.useFakeTimers();
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 72, synced: true }],
    config: { defaultHost: '', hosts: [{ name: 'vm-ada', workspace: '/home/ada', command: [] }] },
  });
  const open = (count: number) => ({
    ...page([event(1)]),
    stats: { ...stats, prs: { ...stats.prs, open: count } },
  });
  vi.mocked(workflow)
    .mockResolvedValueOnce(open(11))
    .mockResolvedValueOnce({
      ...open(0),
      unreachable: [{ name: 'vm-ada', error: 'vm-ada answered too late' }],
    })
    .mockResolvedValueOnce(open(12));
  const totals = () => [...container.querySelectorAll<HTMLElement>('.status-stats > *')];
  const shown = () => ({
    open: container.querySelector('[data-stat="prs-open"] .status-stat-value')?.textContent,
    opacity: totals().map((total) => getComputedStyle(total).opacity),
    heading: container.querySelector('.status-heading')!.textContent,
    latency: container.querySelector('.hosts-block tr[data-host="vm-ada"]')!.children[1]
      .textContent,
  });
  try {
    await render();
    const before = totals();
    const first = shown();
    expect(first).toMatchObject({
      open: '11',
      heading: 'Status boardAll threads',
      latency: '72 ms',
    });
    expect(before).toHaveLength(5);
    await act(async () => row('threads'));
    await tick();
    expect(shown()).toEqual({ ...first, latency: '72 ms · stats pending' });
    await act(async () => row('threads'));
    await tick();
    expect(shown()).toEqual({ ...first, open: '12' });
    expect(totals().every((total, index) => total === before[index])).toBe(true);
  } finally {
    setHostsForTest({});
    style.remove();
  }
});

it('counts Running, Waiting and Idle from the same thread snapshot before the next status page', async () => {
  const thread = (status: Thread['status']) =>
    [
      { id: 'asker', host: 'mac', status, placement: 'active', title: 'Asker' },
      { id: 'resting', host: 'mac', status: 'idle', placement: 'active', title: 'Resting' },
    ] as Thread[];
  vi.mocked(workflow).mockResolvedValue({
    ...page([]),
    stats: {
      ...stats,
      threads: { running: 1, waiting: 0, idle: 1, failed: 0 },
      details: {
        prs: [],
        waiting: [],
        running: [{ kind: 'thread', id: 'asker', threadId: 'asker', label: 'Asker' }],
      },
    },
  });
  const counts = () =>
    Object.fromEntries(
      ['running', 'waiting', 'idle'].map((stat) => [
        stat,
        container.querySelector(`[data-stat="${stat}"] .status-stat-value`)?.textContent,
      ]),
    );
  const listed = (stat: string) =>
    container.querySelector(`[data-stat="${stat}"] [role="dialog"]`)!.textContent;
  await render({ threads: thread('running') });
  expect(counts()).toEqual({ running: '1', waiting: '0', idle: '1' });
  const calls = vi.mocked(workflow).mock.calls.length;
  await render({ threads: thread('waiting') });
  expect(vi.mocked(workflow).mock.calls.length).toBe(calls);
  expect(counts()).toEqual({ running: '0', waiting: '1', idle: '1' });
  expect(listed('waiting')).toContain('Asker');
  expect(listed('running')).not.toContain('Asker');
});

it('shows fresh totals once held ones are 30 s old, as for a connected peer too old for cross-host status', async () => {
  vi.useFakeTimers();
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 72, synced: true }],
    config: { defaultHost: '', hosts: [{ name: 'vm-ada', workspace: '/home/ada', command: [] }] },
  });
  const open = (count: number) => ({
    ...page([event(1)]),
    stats: { ...stats, prs: { ...stats.prs, open: count } },
  });
  vi.mocked(workflow)
    .mockResolvedValueOnce(open(11))
    .mockResolvedValue({
      ...open(4),
      unreachable: [{ name: 'vm-ada', error: 'runs a River Pilot without cross-host status; update it' }],
    });
  const value = () =>
    container.querySelector('[data-stat="prs-open"] .status-stat-value')?.textContent;
  try {
    await render();
    await act(async () => row('threads'));
    await tick();
    expect(value()).toBe('11');
    await act(async () => vi.advanceTimersByTimeAsync(31_000));
    expect(value()).toBe('4');
    expect(
      container.querySelector('.hosts-block tr[data-host="vm-ada"]')!.children[1].textContent,
    ).toBe('72 ms · stats pending');
    const calls = vi.mocked(workflow).mock.calls.length;
    await act(async () => vi.advanceTimersByTimeAsync(60_000));
    expect(vi.mocked(workflow).mock.calls.length).toBe(calls);
  } finally {
    setHostsForTest({});
  }
});

it('keeps every total still and the same width at zero, nine, ten and ninety-nine', async () => {
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  const threads = (running: number) =>
    Array.from({ length: running }, (_, index) => ({
      id: `run-${index}`,
      status: 'running',
      placement: 'active',
    })) as Thread[];
  const shown = () => ({
    animated: [...container.querySelectorAll<HTMLElement>('.status-stats *')].filter(
      (element) => !['', 'none'].includes(getComputedStyle(element).animation),
    ),
    widths: [...container.querySelectorAll<HTMLElement>('.status-stats .status-stat-value')].map(
      (value) => getComputedStyle(value).minWidth,
    ),
  });
  try {
    await render({ threads: threads(0) });
    const first = shown();
    expect(first.animated).toEqual([]);
    expect(
      first.widths.every((width) => width.endsWith('ch') && Number.parseFloat(width) >= 2),
    ).toBe(true);
    for (const running of [9, 10, 99]) {
      await render({ threads: threads(running) });
      expect(container.querySelector('[data-stat="running"] .status-stat-value')?.textContent).toBe(
        String(running),
      );
      expect(shown()).toEqual(first);
    }
  } finally {
    style.remove();
  }
});

it('follows appended activity only after returning to the newest bottom row', async () => {
  vi.useFakeTimers();
  const first = Array.from({ length: 100 }, (_, index) => event(index));
  vi.mocked(workflow)
    .mockResolvedValueOnce(page(first))
    .mockResolvedValueOnce(page([event(-1), ...first]))
    .mockResolvedValueOnce(page([event(-2), event(-1), ...first]))
    .mockResolvedValueOnce(page([event(-3), event(-2), event(-1), ...first]));
  await render();
  expect(history().scrollTop).toBe(100 * 32 - 480);
  await act(async () => row('journal'));
  await tick();
  expect(history().scrollTop).toBe(101 * 32 - 480);
  expect(rows().at(-1)?.dataset.statusId).toBe(event(-1).id);
  await scrollTo(1000);
  const anchor = rows().map((row) => row.dataset.statusId);
  await act(async () => row('journal'));
  await tick();
  expect(history().scrollTop).toBe(1000);
  expect(rows().map((row) => row.dataset.statusId)).toEqual(anchor);
  await scrollTo(102 * 32 - 480);
  await act(async () => row('journal'));
  await tick();
  expect(history().scrollTop).toBe(103 * 32 - 480);
  expect(rows().at(-1)?.dataset.statusId).toBe(event(-3).id);
});

it('bottom-aligns short history as new events arrive', async () => {
  vi.useFakeTimers();
  vi.mocked(workflow)
    .mockResolvedValueOnce(page([event(0)]))
    .mockResolvedValueOnce(page([event(-1), event(0)]));
  await render();
  expect(rows()[0].style.top).toBe('448px');
  await act(async () => row('journal'));
  await tick();
  expect(rows().map((row) => row.dataset.statusId)).toEqual([event(0).id, event(-1).id]);
  expect(rows().map((row) => row.style.top)).toEqual(['416px', '448px']);
  expect(history().scrollTop).toBe(0);
});

it.each([cursor, null])(
  'keeps lifecycle rows a refresh with cursor %j no longer lists',
  async (next) => {
    vi.useFakeTimers();
    const created = event(1, { kind: 'created' });
    const older = event(2);
    const oldest = event(3);
    const spawn = event(0, { kind: 'spawn' });
    vi.mocked(workflow)
      .mockResolvedValueOnce(page([created, older, oldest], cursor))
      .mockResolvedValueOnce(page([spawn, older], next));
    await render();
    await act(async () => row('journal'));
    await tick();
    expect(rows().map((row) => row.dataset.statusId)).toEqual(
      [oldest, older, created, spawn].map((entry) => entry.id),
    );
    expect(more()).toBe(true);
  },
);

it('keeps the rows a refresh skips and does not scan older pages for them', async () => {
  vi.useFakeTimers();
  const first = Array.from({ length: 100 }, (_, index) => event(index));
  const refreshed = [event(-1), ...first.slice(2), event(100)];
  vi.mocked(workflow)
    .mockResolvedValueOnce(page(first, cursor))
    .mockResolvedValueOnce(page(refreshed, cursor));
  await render();
  await act(async () => row('journal'));
  await tick();
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(container.querySelector<HTMLOListElement>('.status-events')!.style.height).toBe(
    `${102 * 32}px`,
  );
  expect(rows().at(-1)?.dataset.statusId).toBe(event(-1).id);
  expect(
    rows().filter(
      (row) => row.dataset.statusId === first[0].id || row.dataset.statusId === first[1].id,
    ),
  ).toHaveLength(2);
  vi.mocked(workflow).mockResolvedValueOnce(page([event(101)]));
  await scrollTo(0);
  await topVisible(true);
  expect(workflow).toHaveBeenLastCalledWith('', 'status_activity', {
    before: cursor,
    limit: 100,
    hosts: true,
  });
});

it('places new rows with equal timestamps by source and sequence, keeping shown rows', async () => {
  vi.useFakeTimers();
  const at = event(0).at;
  const old = event(0, { cursor: { at, source: 1, id: 8 } });
  const tail = event(1, { at, cursor: { at, source: 0, id: 5 } });
  const incoming = event(-1, { at, cursor: { at, source: 0, id: 7 } });
  const boundary = event(2, { at, cursor: { at, source: 0, id: 4 } });
  vi.mocked(workflow)
    .mockResolvedValueOnce(page([old, tail], cursor))
    .mockResolvedValueOnce(page([incoming, boundary], cursor));
  await render();
  await act(async () => row('journal'));
  await tick();
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(rows().map((row) => row.dataset.statusId)).toEqual([
    boundary.id,
    tail.id,
    old.id,
    incoming.id,
  ]);
});

it('keeps a short history live after an empty older page', async () => {
  vi.useFakeTimers();
  vi.mocked(workflow)
    .mockResolvedValueOnce({ ...page([event(1)], cursor), cursor: { mac: null, vm: cursor } })
    .mockResolvedValueOnce({ ...page([], cursor), cursor: { mac: null, vm: cursor } })
    .mockResolvedValueOnce({
      ...page([event(0), event(1)], cursor),
      cursor: { mac: null, vm: cursor },
    });
  await render();
  await topVisible(true);
  expect(workflow).toHaveBeenCalledTimes(2);
  await act(async () => row('journal'));
  await tick();
  expect(rows().map((row) => row.dataset.statusId)).toEqual([event(1).id, event(0).id]);
});

it('loads every page between a refresh and the rows already shown, leaving no gap', async () => {
  vi.useFakeTimers();
  const original = event(200);
  const incoming = Array.from({ length: 200 }, (_, index) => event(index));
  vi.mocked(workflow)
    .mockResolvedValueOnce(page([original]))
    .mockResolvedValueOnce(page(incoming.slice(0, 100), cursor))
    .mockResolvedValueOnce(page([...incoming.slice(100), original]));
  await render();
  await act(async () => row('journal'));
  await tick();
  expect(workflow).toHaveBeenCalledTimes(3);
  expect(workflow).toHaveBeenLastCalledWith('', 'status_activity', {
    before: cursor,
    limit: 100,
    hosts: true,
  });
  expect(container.querySelector<HTMLOListElement>('.status-events')!.style.height).toBe(
    `${201 * 32}px`,
  );
  expect(rows().at(-1)?.dataset.statusId).toBe(event(0).id);
});

it('leaves every row, its node, its place and the list extent as they were across refreshes with nothing new', async () => {
  vi.useFakeTimers();
  const shown = Array.from({ length: 10 }, (_, index) => event(index));
  vi.mocked(workflow).mockResolvedValue(page(shown));
  await render();
  const nodes = rows();
  const places = nodes.map((node) => node.style.top);
  const extent = container.querySelector<HTMLElement>('.status-events')!.style.height;
  for (let refresh = 0; refresh < 3; refresh++) {
    await act(async () => row('threads'));
    await tick();
    expect(rows()).toHaveLength(nodes.length);
    expect(rows().every((node, index) => node === nodes[index])).toBe(true);
    expect(rows().map((node) => node.style.top)).toEqual(places);
    expect(container.querySelector<HTMLElement>('.status-events')!.style.height).toBe(extent);
  }
  vi.mocked(workflow).mockResolvedValue(page([event(0), event(1)]));
  await act(async () => row('threads'));
  await tick();
  expect(rows().map((node) => node.dataset.statusId)).toEqual(
    shown.toReversed().map((row) => row.id),
  );
});

/**
 * Each place's time, parsed once: the fake daemons compare every row they
 * hold on every read, and parsing the times again for each comparison was a
 * quarter of the cost of the tests that page to the cap.
 */
const parsedTimes = new Map<string, number>();
const timeOf = (at: string) => {
  let time = parsedTimes.get(at);
  if (time === undefined) parsedTimes.set(at, (time = Date.parse(at)));
  return time;
};
/** Places compared as the daemon orders them. */
const placeOrder = (left: ActivityCursor, right: ActivityCursor) =>
  timeOf(left.at) - timeOf(right.at) || left.source - right.source || left.id - right.id;
/** A daemon without per-host places whose `count` rows are held in memory. */
const olderDaemon = (count: number, host?: string) => {
  const all = Array.from({ length: count }, (_, index) => event(index));
  const answer = (input: unknown): StatusActivity => {
    const before = (input as { before?: ActivityCursor | null }).before;
    const rest = before ? all.filter((row) => placeOrder(row.cursor, before) < 0) : all;
    const slice = rest.slice(0, 100);
    return { ...page(slice, rest.length > 100 ? slice.at(-1)!.cursor : null), host };
  };
  return Object.assign(answer, { all });
};
/** A paged daemon `mac` linked to the other hosts, each host's rows held in memory, newest first. */
const pagedDaemon = (hosts: Record<string, ActivityEvent[]>, away: Set<string>) =>
  vi.fn((input: unknown): StatusActivity => {
    const asked = (input as { cursor?: Record<string, ActivityCursor | null> }).cursor;
    // Each host's rows past its place, worked out once for this read.
    const remaining = new Map(
      Object.keys(hosts).map((host) => [
        host,
        asked && !(host in asked)
          ? []
          : hosts[host].filter((row) => {
              const at = asked?.[host];
              return at !== null && (!at || placeOrder(row.cursor, at) < 0);
            }),
      ]),
    );
    const rest = (host: string) => remaining.get(host)!;
    const events = Object.keys(hosts)
      .filter((host) => !away.has(host))
      .flatMap(rest)
      .sort((left, right) => placeOrder(right.cursor, left.cursor))
      .slice(0, 100);
    const cursor = Object.fromEntries(
      Object.keys(hosts).map((host) => {
        if (away.has(host)) return [host, asked?.[host] ?? null];
        const held = events.filter((row) => (row.host ?? 'mac') === host);
        const top = asked?.[host] ?? { at: '9999-12-31T00:00:00.000Z', source: 9, id: 1e9 };
        return [host, rest(host).length > held.length ? (held.at(-1)?.cursor ?? top) : null];
      }),
    );
    const more = Object.values(cursor).some(Boolean);
    return {
      ...page(events, more ? (events.at(-1)?.cursor ?? null) : null),
      host: 'mac',
      cursor,
      unreachable: [...away].map((host) => ({ name: host, host, error: 'away' })),
    };
  });
const mine = (index: number) => event(2 * index);
const theirs = (index: number) => event(2 * index + 1, { id: `vm:journal:${index}`, host: 'vm' });
const asksLocal = (input: unknown) => !!(input as { local?: boolean } | undefined)?.local;
const settle = async () => {
  for (let round = 0; round < 40; round++) await act(async () => {});
};
const tallHistory = () =>
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockImplementation(function (
    this: HTMLElement,
  ) {
    if (this.classList.contains('status-split')) return 840;
    return this.classList.contains('status-history') ? 480 : 0;
  });
const extent = () => container.querySelector<HTMLElement>('.status-events')!.style.height;
/** Rows the list holds, read from its extent: every row is 32 px. */
const rowsByExtent = () => parseFloat(extent()) / 32;
/** Reads older pages at the top until `pages` pages are shown. */
const readToTheEnd = async (pages: number) => {
  for (let read = 1; read < pages; read++) {
    await scrollTo(0);
    await topVisible(true);
    await topVisible(false);
  }
  await settle();
};
// Cases that page to the cap: a case that reads its way to the cap makes a
// read for each page, each mounting the rows a page brings into view, with
// their chips, in React's development build under jsdom. That rendering is
// what these cases check, so their cost grows with the cap. They page to this
// file's `CAP`, a fifth of the real one, and take 0.4 to 2.2 s each alone;
// tests/status-board-cap.test.tsx trims at the real cap. Each keeps the
// limit it had when they paged to the real cap, where each took 1.9 to 3.6 s
// in CI.

/** The first row in view and its distance from the top of the viewport. */
const inView = () => {
  const top = history().scrollTop;
  const first = rows().find((node) => parseFloat(node.style.top) >= top)!;
  return { id: first.dataset.statusId, at: parseFloat(first.style.top) - top };
};

const mounted = () => rows().length;
const viewportRows = Math.ceil(480 / 32) + 2 * 5 + 1;

// Pages to the cap: see "Cases that page to the cap".
it('holds no more rows than the cap and mounts only the rows in view, however far the view jumps', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = olderDaemon(CAP + 500, 'mac');
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await render();
  await readToTheEnd((CAP + 500) / 100 + 1);
  expect(rowsByExtent()).toBeLessThanOrEqual(CAP);
  expect(mounted()).toBeLessThanOrEqual(viewportRows);
  await scrollTo((CAP / 2) * 32);
  await settle();
  expect(mounted()).toBeLessThanOrEqual(viewportRows);
  expect(rowsByExtent()).toBeLessThanOrEqual(CAP);
}, 20_000);

/** A daemon of `count` rows that also gains `newer` rows above them, newest first. */
const growingDaemon = (count: number) => {
  const daemon = olderDaemon(count, 'mac');
  let made = 0;
  const grow = (rows: number) => {
    const newer = Array.from({ length: rows }, (_, index) =>
      event(-1 - made - index, { id: `new:${made + index}` }),
    );
    made += rows;
    daemon.all.unshift(...newer.toReversed());
    return newer;
  };
  return Object.assign(daemon, { grow });
};

/** Just past the newest row dropped below `oldest`, in a newest-first history: where paging older resumes. */
const pastNewestDropped = (history: ActivityEvent[], oldest: string) => {
  const dropped = history[history.findIndex((row) => row.id === oldest) + 1].cursor;
  return { ...dropped, id: dropped.id + 1 };
};

// Pages to the cap: see "Cases that page to the cap".
it('drops the oldest rows with nothing in view moving and reads them back from just past the newest dropped row', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = growingDaemon(CAP - 50);
  let holding = false;
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    if (asksLocal(input)) return new Promise(() => {});
    const answer = daemon(input);
    if (holding) await new Promise(() => {});
    return answer;
  });
  await render();
  await readToTheEnd(CAP / 100);
  await scrollTo((CAP - 50) * 32 - 2_000);
  await settle();
  const before = inView();
  daemon.grow(150);
  await act(async () => row('journal'));
  await tick();
  await settle();
  expect(inView()).toEqual(before);
  expect(heldStatusRows()).toBe(CAP);
  const calls = vi.mocked(workflow).mock.calls.length;
  holding = true;
  await scrollTo(0);
  await topVisible(true);
  const oldest = rows()[0].dataset.statusId;
  expect(vi.mocked(workflow).mock.calls.length).toBe(calls + 1);
  expect(vi.mocked(workflow).mock.lastCall?.[2]).toMatchObject({
    before: pastNewestDropped(daemon.all, oldest!),
  });
}, 20_000);

// Pages to the cap: see "Cases that page to the cap".
it("reads dropped rows back by each host's place on a paged daemon", async () => {
  vi.useFakeTimers();
  tallHistory();
  const hosts = {
    mac: Array.from({ length: (CAP - 50) / 2 }, (_, index) => mine(index + 100)),
    vm: Array.from({ length: (CAP - 50) / 2 }, (_, index) => theirs(index + 100)),
  };
  const daemon = pagedDaemon(hosts, new Set());
  let holding = false;
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    if (asksLocal(input)) return new Promise(() => {});
    const answer = daemon(input);
    if (holding) await new Promise(() => {});
    return answer;
  });
  await render();
  await readToTheEnd(CAP / 100);
  await scrollTo((CAP - 50) * 32 - 2_000);
  await settle();
  hosts.mac = [...Array.from({ length: 75 }, (_, index) => mine(index)), ...hosts.mac];
  hosts.vm = [...Array.from({ length: 75 }, (_, index) => theirs(index)), ...hosts.vm];
  await act(async () => row('journal'));
  await tick();
  await settle();
  expect(heldStatusRows()).toBe(CAP);
  const calls = daemon.mock.calls.length;
  holding = true;
  await scrollTo(0);
  await topVisible(true);
  const asked = daemon.mock.calls[calls]?.[0] as { cursor: Record<string, ActivityCursor> };
  const oldest = (host: string) =>
    rows().find((node) => node.dataset.statusId!.startsWith('vm:') === (host === 'vm'))!.dataset
      .statusId;
  expect(asked.cursor.mac).toEqual(pastNewestDropped(hosts.mac, oldest('mac')!));
  expect(asked.cursor.vm).toEqual(pastNewestDropped(hosts.vm, oldest('vm')!));
}, 20_000);

/** Every row id in the last `count` rows of the list, top to bottom, read by scrolling. */
const idsNearBottom = async (count: number) => {
  const list = parseFloat(extent());
  const seen: string[] = [];
  for (let top = Math.max(0, list - count * 32); top < list; top += 320) {
    await scrollTo(top);
    for (const node of rows()) seen.push(node.dataset.statusId!);
  }
  return [...new Set(seen)];
};

// After paging to the cap, this case and "runs one read toward the shown
// rows at a time" read about two thirds of the cap and the whole cap again by
// scrolling, mounting each row they read by design. Each keeps the limit it
// had when they paged to the real cap.
it('holds no more rows than the cap while parked at the top, then shows every missed row once below after a failed catch-up and with more than a page arriving meanwhile, with nothing in view moving', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = growingDaemon(CAP - 50);
  // A page at a time, for a twentieth of the cap's pages: some way below it.
  const refreshes = CAP / 200;
  let calls = 0;
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    if (asksLocal(input)) return new Promise(() => {});
    if (calls && ++calls === 6) throw new Error('offline');
    if (calls === 9) daemon.grow(150);
    return daemon(input);
  });
  await render();
  await readToTheEnd(CAP / 100);
  for (let refresh = 0; refresh < refreshes; refresh++) {
    daemon.grow(100);
    await act(async () => row('journal'));
    await tick();
    await settle();
    expect(rowsByExtent()).toBeLessThanOrEqual(CAP);
  }
  expect(container.querySelector('.status-history-heading .status-history-behind')).not.toBeNull();
  calls = 1;
  await scrollTo(parseFloat(extent()) - 480);
  const before = inView();
  await settle();
  expect(calls).toBe(6);
  expect(inView()).toEqual(before);
  await act(async () => vi.advanceTimersByTimeAsync(1_000));
  await settle();
  expect(inView()).toEqual(before);
  await act(async () => row('journal'));
  await tick();
  await settle();
  expect(container.querySelector('.status-history-behind')?.textContent).toContain('new below');
  await scrollTo(parseFloat(extent()) - 480);
  await settle();
  expect(rowsByExtent()).toBeLessThanOrEqual(CAP);
  expect(container.querySelector('.status-history-behind')).toBeNull();
  const shown = await idsNearBottom(refreshes * 100 + 300);
  const missed = daemon.all.filter((row) => row.id.startsWith('new:')).map((row) => row.id);
  expect(missed).toHaveLength(refreshes * 100 + 150);
  expect(missed.filter((id) => !shown.includes(id))).toEqual([]);
  expect(shown.filter((id) => missed.includes(id))).toHaveLength(refreshes * 100 + 150);
}, 60_000);

// Pages to the cap: see "Cases that page to the cap".
it('offers a jump to the latest rows when more than the cap arrived away from the bottom, holding at most twice that while it reads, with nothing moving until the jump', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = growingDaemon(CAP - 50);
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await render();
  await readToTheEnd(CAP / 100);
  daemon.grow(50);
  await act(async () => row('journal'));
  await tick();
  await settle();
  daemon.grow(CAP + 500);
  await act(async () => row('journal'));
  await tick();
  await settle();
  await scrollTo(parseFloat(extent()) - 480);
  const before = inView();
  await settle();
  expect(inView()).toEqual(before);
  expect(peakStatusRows()).toBeLessThanOrEqual(2 * CAP);
  expect(heldStatusRows()).toBeLessThanOrEqual(CAP);
  const jump = container.querySelector<HTMLButtonElement>(
    '.status-history-heading button.status-history-behind',
  );
  expect(jump?.textContent).toContain('Jump to latest');
  await act(async () => jump!.click());
  await settle();
  expect(heldStatusRows()).toBe(100);
  expect(rows().at(-1)!.dataset.statusId).toBe(daemon.all[0].id);
  expect(container.querySelector('.status-history-behind')).toBeNull();
}, 20_000);

// Pages to the cap: see "Cases that page to the cap".
it('reads back a late row dropped from the bottom, though newer rows stayed above it', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = growingDaemon(CAP + 100);
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await render();
  await readToTheEnd(CAP / 100 - 1);
  daemon.all.splice(51, 0, event(50.5, { id: 'late' }));
  await act(async () => row('journal'));
  await tick();
  await settle();
  await readToTheEnd(2);
  expect(heldStatusRows()).toBe(CAP);
  expect(container.querySelector('.status-history-behind')).not.toBeNull();
  daemon.grow(200);
  await scrollTo(parseFloat(extent()) - 480);
  for (let round = 0; round < 3; round++) {
    await tick();
    await settle();
  }
  expect(await idsNearBottom(200)).toContain('late');
}, 20_000);

// Mounts each of the rows it reads by scrolling: see the limit on
// "holds no more rows than the cap while parked at the top".
it('runs one read toward the shown rows at a time, letting go of a read cut short by hiding the board', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = growingDaemon(CAP - 50);
  // Most of the cap arrives below, leaving room under it for the trim's two
  // pages and the viewport, as at the real cap.
  const growth = CAP - Math.max(CAP / 10, 300);
  let hold = false;
  const held: (() => void)[] = [];
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    if (asksLocal(input)) return new Promise(() => {});
    const answer = daemon(input);
    if (hold && (input as { before?: unknown }).before)
      await new Promise<void>((done) => held.push(done));
    return answer;
  });
  await render();
  await readToTheEnd(CAP / 100);
  daemon.grow(50);
  await act(async () => row('journal'));
  await tick();
  await settle();
  daemon.grow(growth);
  await act(async () => row('journal'));
  await tick();
  await settle();
  hold = true;
  for (let reopen = 0; reopen < 3; reopen++) {
    await scrollTo(parseFloat(extent()) - 480);
    await settle();
    expect(liveStatusRows()).toBeLessThanOrEqual(2 * CAP);
    await render({ active: false });
    expect(liveStatusRows()).toBeLessThanOrEqual(CAP);
    await render({ active: true });
    await tick();
    await settle();
  }
  hold = false;
  await act(async () => {
    for (const done of held.splice(0)) done();
  });
  await scrollTo(parseFloat(extent()) - 480);
  for (let round = 0; round < 3; round++) {
    await tick();
    await settle();
  }
  expect(peakStatusRows()).toBeLessThanOrEqual(2 * CAP);
  const shown = await idsNearBottom(growth + 200);
  const missed = daemon.all.filter((row) => row.id.startsWith('new:')).map((row) => row.id);
  expect(missed.filter((id) => !shown.includes(id))).toEqual([]);
  expect(shown.filter((id) => id.startsWith('new:'))).toHaveLength(missed.length);
}, 120_000);

// Pages to the cap: see "Cases that page to the cap".
it('reads back a late row through a second drop of both hosts before the catch-up', async () => {
  vi.useFakeTimers();
  tallHistory();
  const hosts = {
    mac: Array.from({ length: CAP / 2 + 1 }, (_, index) => mine(index)),
    vm: Array.from({ length: CAP / 2 + 1 }, (_, index) => theirs(index)),
  };
  const daemon = pagedDaemon(hosts, new Set());
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await render();
  await readToTheEnd(CAP / 100 - 1);
  hosts.mac = [...hosts.mac, event(40.5, { id: 'mac:late' })];
  await act(async () => row('journal'));
  await tick();
  await settle();
  await readToTheEnd(2);
  await readToTheEnd(2);
  expect(heldStatusRows()).toBe(CAP);
  expect(container.querySelector('.status-history-behind')).not.toBeNull();
  const newer = [
    ...Array.from({ length: 148 }, (_, index) => mine(-1 - index)),
    ...Array.from({ length: 149 }, (_, index) => theirs(-1 - index)),
  ];
  hosts.mac = [...newer.filter((row) => row.host === undefined), ...hosts.mac];
  hosts.vm = [...newer.filter((row) => row.host === 'vm'), ...hosts.vm];
  await scrollTo(parseFloat(extent()) - 480);
  for (let round = 0; round < 3; round++) {
    await tick();
    await settle();
  }
  const shown = await idsNearBottom(400);
  const dropped = ['mac:late', mine(0).id, theirs(0).id];
  expect(dropped.filter((id) => !shown.includes(id))).toEqual([]);
  expect(newer.map((row) => row.id).filter((id) => !shown.includes(id))).toEqual([]);
  expect(heldStatusRows()).toBeLessThanOrEqual(CAP);
}, 20_000);

// Pages to the cap: see "Cases that page to the cap".
it('lets a catch-up ended while it waits for its first page publish nothing when that page lands', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = growingDaemon(CAP - 50);
  let gate = false;
  const held: (() => void)[] = [];
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    if (asksLocal(input)) return new Promise(() => {});
    if (!gate) return daemon(input);
    gate = false;
    return new Promise((done) => held.push(() => done(daemon(input))));
  });
  await render();
  await readToTheEnd(CAP / 100);
  for (let refresh = 0; refresh < 2; refresh++) {
    daemon.grow(100);
    await act(async () => row('journal'));
    await tick();
    await settle();
  }
  expect(container.querySelector('.status-history-behind')).not.toBeNull();
  gate = true;
  await scrollTo(parseFloat(extent()) - 480);
  await settle();
  await render({ active: false });
  await render({ active: true });
  await tick();
  await settle();
  expect(container.querySelector('.status-history-behind')).toBeNull();
  const missed = daemon.all.filter((row) => row.id.startsWith('new:')).map((row) => row.id);
  const caught = await idsNearBottom(400);
  expect(missed.filter((id) => !caught.includes(id))).toEqual([]);
  const calls = vi.mocked(workflow).mock.calls.length;
  const later = daemon.grow(30).map((row) => row.id);
  await act(async () => {
    for (const release of held.splice(0)) release();
  });
  await settle();
  expect(vi.mocked(workflow).mock.calls.length).toBe(calls);
  const shown = await idsNearBottom(400);
  expect(later.filter((id) => shown.includes(id))).toEqual([]);
}, 20_000);

// Pages to the cap: see "Cases that page to the cap".
it('retries a catch-up that failed before the board was hidden, once it reopens', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = growingDaemon(CAP - 50);
  let failNext = false;
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    if (asksLocal(input)) return new Promise(() => {});
    if (failNext) {
      failNext = false;
      throw new Error('offline');
    }
    return daemon(input);
  });
  await render();
  await readToTheEnd(CAP / 100);
  for (let refresh = 0; refresh < 2; refresh++) {
    daemon.grow(100);
    await act(async () => row('journal'));
    await tick();
    await settle();
  }
  failNext = true;
  await scrollTo(parseFloat(extent()) - 480);
  await settle();
  expect(container.querySelector('.status-history-behind')).not.toBeNull();
  await render({ active: false });
  await render({ active: true });
  await settle();
  expect(container.querySelector('.status-history-behind')).not.toBeNull();
  await act(async () => vi.advanceTimersByTimeAsync(1_000));
  await settle();
  expect(container.querySelector('.status-history-behind')).toBeNull();
  const shown = await idsNearBottom(400);
  const missed = daemon.all.filter((row) => row.id.startsWith('new:')).map((row) => row.id);
  expect(missed.filter((id) => !shown.includes(id))).toEqual([]);
}, 20_000);

// Pages to the cap: see "Cases that page to the cap".
it('keeps paging an older daemon from its own oldest row when only peer rows are dropped from the top', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = olderDaemon(CAP + 500, 'mac');
  const peers = Array.from({ length: 150 }, (_, index) =>
    event(20_000 + index, { id: `vm:old:${index}`, host: 'vm' }),
  );
  let withPeers = false;
  let holding = false;
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    if (asksLocal(input)) return new Promise(() => {});
    const answer = daemon(input);
    if (holding) await new Promise(() => {});
    const before = (input as { before?: unknown }).before;
    return withPeers && !before ? { ...answer, peerEvents: peers } : answer;
  });
  await render();
  await readToTheEnd(CAP / 100 - 1);
  await scrollTo((CAP / 2) * 32);
  await settle();
  withPeers = true;
  await act(async () => row('journal'));
  await tick();
  await settle();
  expect(heldStatusRows()).toBe(CAP);
  const calls = vi.mocked(workflow).mock.calls.length;
  holding = true;
  await scrollTo(0);
  await topVisible(true);
  expect(vi.mocked(workflow).mock.calls.length).toBe(calls + 1);
  expect(vi.mocked(workflow).mock.lastCall?.[2]).toMatchObject({
    before: daemon.all[CAP - 101].cursor,
  });
}, 20_000);

// Pages to the cap: see "Cases that page to the cap".
it('reads back every row of a host dropped whole from the bottom, after it was unreachable, with a bounded number of reads', async () => {
  vi.useFakeTimers();
  tallHistory();
  const hosts = {
    mac: Array.from({ length: CAP + 300 }, (_, index) => mine(index + 25)),
    vm: Array.from({ length: 50 }, (_, index) => theirs(index)),
  };
  const away = new Set<string>();
  const daemon = pagedDaemon(hosts, away);
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await render();
  await readToTheEnd(Math.ceil((CAP + 350) / 100));
  expect(heldStatusRows()).toBeLessThanOrEqual(CAP);
  expect(rows().some((node) => node.dataset.statusId!.startsWith('vm:'))).toBe(false);
  hosts.mac = [...Array.from({ length: 30 }, (_, index) => mine(-1 - index)), ...hosts.mac];
  hosts.vm = [...Array.from({ length: 30 }, (_, index) => theirs(-1 - index)), ...hosts.vm];
  away.add('vm');
  const reads = daemon.mock.calls.length;
  await scrollTo(parseFloat(extent()) - 480);
  await act(async () => vi.advanceTimersByTimeAsync(10_000));
  await settle();
  expect(daemon.mock.calls.length - reads).toBeLessThanOrEqual(5 * 6);
  expect(container.querySelector('.status-history-behind')).not.toBeNull();
  away.delete('vm');
  await act(async () => vi.advanceTimersByTimeAsync(30_000));
  await settle();
  const shown = await idsNearBottom(600);
  const vm = hosts.vm.map((row) => row.id);
  expect(vm.filter((id) => !shown.includes(id))).toEqual([]);
  expect(shown.filter((id) => id.startsWith('vm:'))).toHaveLength(vm.length);
  expect(container.querySelector('.status-history-behind')).toBeNull();
}, 20_000);

it('reads a host whose newer rows a full refresh page left out, though the page holds none of its rows', async () => {
  vi.useFakeTimers();
  const hosts = {
    mac: Array.from({ length: 100 }, (_, index) => mine(index + 300)),
    vm: Array.from({ length: 100 }, (_, index) => theirs(index + 300)),
  };
  const daemon = pagedDaemon(hosts, new Set());
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await render();
  await readToTheEnd(2);
  hosts.mac = [
    ...Array.from({ length: 200 }, (_, index) => event(-1 - index, { id: `mac:new:${index}` })),
    ...hosts.mac,
  ];
  hosts.vm = [...Array.from({ length: 100 }, (_, index) => theirs(index + 200)), ...hosts.vm];
  await act(async () => row('journal'));
  await tick();
  await settle();
  expect(extent()).toBe(`${(200 + 200 + 100) * 32}px`);
});

it("pages a host's older rows when a refresh first names it, though the other hosts were read to the end", async () => {
  vi.useFakeTimers();
  tallHistory();
  const hosts: Record<string, ActivityEvent[]> = {
    mac: Array.from({ length: 20 }, (_, index) => mine(index)),
  };
  const daemon = pagedDaemon(hosts, new Set());
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await render();
  hosts.vm = Array.from({ length: 250 }, (_, index) => theirs(index));
  await act(async () => row('journal'));
  await tick();
  await settle();
  const calls = daemon.mock.calls.length;
  await scrollTo(0);
  await topVisible(true);
  await settle();
  const asked = daemon.mock.calls[calls]?.[0] as { cursor: Record<string, ActivityCursor | null> };
  expect(asked.cursor.vm).toEqual(hosts.vm[79].cursor);
  expect(extent()).toBe(`${(20 + 80 + 100) * 32}px`);
});

/** A paged daemon of 100 shown `mac` rows; `arrive(count)` adds newer ones, newest first. */
const growingPaged = () => {
  const hosts = { mac: Array.from({ length: 100 }, (_, index) => mine(index + 5_000)) };
  const daemon = pagedDaemon(hosts, new Set());
  let made = 0;
  const arrive = (count: number) => {
    const newer = Array.from({ length: count }, (_, index) =>
      event(-1 - made - index, { id: `new:${made + index}` }),
    );
    made += count;
    hosts.mac = [...newer.toReversed(), ...hosts.mac];
  };
  return Object.assign(daemon, { hosts, arrive });
};
const refresh = async () => {
  await act(async () => row('journal'));
  await tick();
  await settle();
};

it('reads every row past a short refresh page and rows tied with the newest shown row', async () => {
  vi.useFakeTimers();
  const daemon = growingPaged();
  let filtered = false;
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    if (asksLocal(input)) return new Promise(() => {});
    const answer = daemon(input);
    if (!filtered || (input as { cursor?: unknown }).cursor) return answer;
    filtered = false;
    return { ...answer, events: answer.events.slice(0, 85) };
  });
  await render();
  const newest = daemon.hosts.mac[0];
  const tied = [1, 2].map((step) =>
    event(0, {
      id: `tie:${step}`,
      at: newest.at,
      cursor: { ...newest.cursor, id: newest.cursor.id + step },
    }),
  );
  daemon.hosts.mac = [...tied.toReversed(), ...daemon.hosts.mac];
  daemon.arrive(150);
  filtered = true;
  await refresh();
  expect(extent()).toBe(`${(100 + 2 + 150 - 15) * 32}px`);
});

it('fills every gap in one refresh, however many rows arrived and however often', async () => {
  vi.useFakeTimers();
  const daemon = growingPaged();
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await render();
  // Fifteen pages: far more than a refresh page, and below this file's cap.
  daemon.arrive(1_500);
  await refresh();
  expect(extent()).toBe(`${1_600 * 32}px`);
  daemon.arrive(200);
  await refresh();
  expect(extent()).toBe(`${1_800 * 32}px`);
});

it('keeps nothing from a refresh whose read fails, and reads the whole gap on the next', async () => {
  vi.useFakeTimers();
  const daemon = growingPaged();
  let reads = 0;
  let failAt = 0;
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    if (asksLocal(input)) return new Promise(() => {});
    if (failAt && ++reads === failAt) throw new Error('offline');
    return daemon(input);
  });
  await render();
  // Fifteen pages: far more than a refresh page, and below this file's cap.
  daemon.arrive(1_500);
  // Late in the gap: the thirteenth of its fifteen reads.
  failAt = 13;
  await refresh();
  expect(extent()).toBe(`${100 * 32}px`);
  await refresh();
  expect(extent()).toBe(`${1_600 * 32}px`);
});

it('keeps nothing from a refresh cut short by closing the board, and reads the whole gap on reopening', async () => {
  vi.useFakeTimers();
  const daemon = growingPaged();
  let reads = 0;
  let release: (() => void) | undefined;
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    if (asksLocal(input)) return new Promise(() => {});
    if (release === undefined && ++reads === 3) await new Promise<void>((done) => (release = done));
    return daemon(input);
  });
  await render();
  // Fifteen pages: far more than a refresh page, and below this file's cap.
  daemon.arrive(1_500);
  reads = 0;
  await act(async () => row('journal'));
  await tick();
  await render({ active: false });
  await act(async () => release!());
  await settle();
  await render({ active: true });
  await tick();
  await settle();
  expect(extent()).toBe(`${1_600 * 32}px`);
});

/** Renders the board under a navigation entry, keeping the same tree with or without one. */
const renderAt = (entry: NavigationEntry = { location: {} as NavigationEntry['location'] }) =>
  act(async () =>
    root.render(
      <NavigationContext.Provider value={{ history: {} as Navigation, entry }}>
        <StatusBoard
          needs={[]}
          threads={[]}
          warps={[]}
          openThread={openThread}
          filesOf={() => ({ host: null, openDocument: vi.fn() })}
          openEvent={openEvent}
          openWarp={openWarp}
          openMilestone={openMilestone}
          fail={fail}
        />
      </NavigationContext.Provider>,
    ),
  );
const returnTo = (id: string): NavigationEntry => ({
  location: {} as NavigationEntry['location'],
  view: { status: { id, offset: 0, top: 0, height: 480, needsTop: 0 } },
});

it('reads back every row a trim dropped, though a late row was left first', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = growingDaemon(100);
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await render();
  daemon.all.splice(50, 0, event(49.5, { id: 'late' }));
  await act(async () => row('journal'));
  await tick();
  await settle();
  expect(rows().at(-1)!.dataset.statusId).toBe('late');
  daemon.grow(CAP / 2);
  await act(async () => row('journal'));
  await tick();
  await settle();
  await scrollTo(parseFloat(extent()) - 480);
  daemon.grow(CAP / 2 - 1);
  await act(async () => row('journal'));
  await tick();
  await settle();
  expect(heldStatusRows()).toBe(CAP);
  await scrollTo(0);
  await topVisible(true);
  expect(vi.mocked(workflow).mock.lastCall?.[2]).toMatchObject({
    before: { ...event(0).cursor, id: event(0).cursor.id + 1 },
  });
});

// Pages to the cap: see "Cases that page to the cap".
it('restores a saved row older than the rows held when it lies within the cap, dropping nothing', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = olderDaemon(CAP + 500, 'mac');
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await renderAt();
  await readToTheEnd(CAP / 100 - 2);
  await scrollTo((CAP - 200) * 32 - 480);
  expect(heldStatusRows()).toBe(CAP - 200);
  const saved = event(CAP - 150).id;
  await renderAt(returnTo(saved));
  for (let round = 0; round < 5; round++) await settle();
  expect(rows().some((node) => node.dataset.statusId === saved)).toBe(true);
  expect(heldStatusRows()).toBe(CAP - 100);
}, 20_000);

// Pages to the cap: see "Cases that page to the cap".
it('lands at the oldest row held when a saved row lies beyond the cap, without looping', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = olderDaemon(CAP + 500, 'mac');
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await renderAt();
  await readToTheEnd(CAP / 100 - 2);
  await scrollTo((CAP - 200) * 32 - 480);
  await renderAt(returnTo(event(CAP + 400).id));
  for (let round = 0; round < 5; round++) await settle();
  const calls = vi.mocked(workflow).mock.calls.length;
  for (let round = 0; round < 5; round++) await settle();
  expect(vi.mocked(workflow).mock.calls.length).toBe(calls);
  expect(heldStatusRows()).toBeLessThanOrEqual(CAP);
  expect(history().scrollTop).toBe(0);
  expect(rows()[0].dataset.statusId).toBe(event(CAP - 101).id);
}, 20_000);

it('restores a saved row older than the rows held, paging older until it is held, without looping', async () => {
  vi.useFakeTimers();
  tallHistory();
  const daemon = olderDaemon(1_000, 'mac');
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await renderAt();
  await readToTheEnd(3);
  await scrollTo(300 * 32 - 480);
  const saved = event(750).id;
  await renderAt(returnTo(saved));
  for (let round = 0; round < 5; round++) await settle();
  expect(rows().some((node) => node.dataset.statusId === saved)).toBe(true);
  const calls = vi.mocked(workflow).mock.calls.length;
  for (let round = 0; round < 5; round++) await settle();
  expect(vi.mocked(workflow).mock.calls.length).toBe(calls);
});

it('puts a late row at the bottom', async () => {
  vi.useFakeTimers();
  const shown = [event(3), event(2), event(1)];
  const late = event(2.5, { id: 'late' });
  vi.mocked(workflow)
    .mockResolvedValueOnce(page(shown))
    .mockResolvedValueOnce(page([late, ...shown]));
  await render();
  await act(async () => row('journal'));
  await tick();
  expect(rows().map((node) => node.dataset.statusId)).toEqual([
    event(3).id,
    event(2).id,
    event(1).id,
    'late',
  ]);
});

it('reads every page a refresh skipped for one host while another host is away', async () => {
  vi.useFakeTimers();
  const hosts = {
    mac: Array.from({ length: 300 }, (_, index) => mine(index + 250)),
    vm: Array.from({ length: 50 }, (_, index) => theirs(index + 250)),
  };
  const away = new Set<string>();
  const daemon = pagedDaemon(hosts, away);
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    asksLocal(input) ? new Promise(() => {}) : daemon(input),
  );
  await render();
  hosts.mac = [...Array.from({ length: 250 }, (_, index) => mine(index)), ...hosts.mac];
  away.add('vm');
  await act(async () => row('journal'));
  await tick();
  await settle();
  expect(extent()).toBe(`${(100 + 250) * 32}px`);
  expect(rows().at(-1)?.dataset.statusId).toBe(mine(0).id);
  expect(daemon.mock.calls.length).toBeGreaterThanOrEqual(4);
});

it('shows no loading text in Live history while it loads, pages, or refreshes', async () => {
  vi.useFakeTimers();
  let finish!: (value: StatusActivity) => void;
  const pending = () =>
    vi.mocked(workflow).mockReturnValueOnce(new Promise<StatusActivity>((done) => (finish = done)));
  const stray = () => {
    const pane = history().cloneNode(true) as HTMLElement;
    pane.querySelector('.status-events')?.remove();
    const heading = container.querySelector('.status-history-heading')!.textContent;
    return `${heading.replace('Live history', '')}${pane.textContent}`.trim();
  };
  pending();
  await render();
  expect(stray()).toBe('');
  await act(async () =>
    finish(
      page(
        Array.from({ length: 100 }, (_, i) => event(i)),
        cursor,
      ),
    ),
  );
  expect(stray()).toBe('');
  pending();
  await scrollTo(0);
  await topVisible(true);
  expect(stray()).toBe('');
  await act(async () => finish(page([event(100)], null)));
  pending();
  await act(async () => row('journal'));
  await tick();
  expect(stray()).toBe('');
  await act(async () => finish(page([event(-1)])));
  expect(stray()).toBe('');
});

it('refreshes again when a relevant event arrives while a request is in flight', async () => {
  vi.useFakeTimers();
  let resolve!: (value: StatusActivity) => void;
  vi.mocked(workflow)
    .mockReturnValueOnce(
      new Promise<StatusActivity>((done) => {
        resolve = done;
      }),
    )
    .mockResolvedValueOnce(page([event(-1), event(0)]));
  await render();
  await act(async () => row('items'));
  await tick();
  expect(workflow).toHaveBeenCalledTimes(1);
  await act(async () => resolve(page([event(0)])));
  await tick();
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(rows().map((row) => row.dataset.statusId)).toEqual([event(0).id, event(-1).id]);
});

it('preserves loaded history on refresh failure, retries, and stops hidden subscriptions', async () => {
  vi.useFakeTimers();
  vi.mocked(workflow)
    .mockResolvedValueOnce(page([event(0)]))
    .mockRejectedValueOnce(new Error('database unavailable'))
    .mockResolvedValueOnce(page([event(-1), event(0)]));
  await render();
  await act(async () => row('journal'));
  await tick();
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('database unavailable');
  expect(container.querySelector('.status-history-heading .status-error')).not.toBeNull();
  expect(
    [...container.querySelector('.status-history-pane')!.children].map((child) => child.className),
  ).toEqual(['status-history-heading', 'status-history']);
  expect(rows()).toHaveLength(1);
  await click('.status-error button');
  expect(rows()).toHaveLength(2);
  expect(container.querySelector('[role="alert"]')).toBeNull();
  await render({ active: false });
  expect(unlisten).toHaveBeenCalledWith('river-pilot-needs-human');
  expect(listeners.size).toBe(0);
  await act(async () => row('journal'));
  await tick();
  expect(workflow).toHaveBeenCalledTimes(3);
});

it.each([
  ['the default split', null],
  ['a saved split', '499'],
])(
  'keeps %s and the history viewport in place through a cold load, an error and its retry',
  async (_, saved) => {
    vi.useFakeTimers();
    if (saved) localStorage.setItem(needsHeightKey, saved);
    let finish!: (value: StatusActivity) => void;
    let calls = 0;
    vi.mocked(workflow).mockImplementation((_thread, _operation, input) => {
      if ((input as { local?: boolean } | undefined)?.local) return new Promise(() => {});
      calls += 1;
      if (calls === 1) return new Promise((done) => (finish = done as typeof finish));
      if (calls === 2) return Promise.reject(new Error('database unavailable'));
      return Promise.resolve(page([event(-1), event(0)]));
    });
    const above = (parent: Element, child: Element) =>
      [...parent.children].slice(0, [...parent.children].indexOf(child));
    const geometry = () => {
      const board = container.querySelector('.status-board')!;
      const pane = container.querySelector('.status-history-pane')!;
      return {
        board: above(board, container.querySelector('.status-split')!),
        pane: above(pane, container.querySelector('.status-history')!),
        needs: container.querySelector<HTMLElement>('.status-needs')!.style.height,
      };
    };
    const same = (next: ReturnType<typeof geometry>, first: ReturnType<typeof geometry>) => {
      expect(next.needs).toBe(first.needs);
      expect(next.board.length).toBe(first.board.length);
      expect(next.board.every((node, index) => node === first.board[index])).toBe(true);
      expect(next.pane.length).toBe(first.pane.length);
      expect(next.pane.every((node, index) => node === first.pane[index])).toBe(true);
    };
    await render();
    const first = geometry();
    expect(first.board.map((node) => node.className)).toContain('status-stats');
    await act(async () => finish(page([event(0)])));
    await tick();
    same(geometry(), first);
    await act(async () => row('journal'));
    await tick();
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(
      'database unavailable',
    );
    same(geometry(), first);
    await click('.status-error button');
    expect(container.querySelector('[role="alert"]')).toBeNull();
    same(geometry(), first);
  },
);

it('fits the history error and a compact Retry beside the title in a heading of fixed height', async () => {
  vi.useFakeTimers();
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  const message = `database unavailable: ${'disk I/O error '.repeat(20)}`;
  vi.mocked(workflow)
    .mockResolvedValueOnce(page([event(0)]))
    .mockRejectedValueOnce(new Error(message));
  try {
    await render();
    const heading = container.querySelector<HTMLElement>('.status-history-heading')!;
    const height = getComputedStyle(heading).height;
    expect(height).toBe('22px');
    await act(async () => row('journal'));
    await tick();
    const error = heading.querySelector<HTMLElement>('.status-error')!;
    expect([...heading.children].map((child) => child.tagName)).toEqual(['H2', 'DIV']);
    expect(getComputedStyle(heading).height).toBe(height);
    expect(getComputedStyle(error).position).not.toBe('absolute');
    expect(Number.parseFloat(getComputedStyle(error).minWidth)).toBe(0);
    expect(getComputedStyle(error).whiteSpace).toBe('nowrap');
    expect(Number.parseFloat(getComputedStyle(error.querySelector('button')!).height)).toBeLessThan(
      Number.parseFloat(height),
    );
    expect(error.querySelector('span')!.title).toContain(message.trim());
  } finally {
    style.remove();
  }
});

it('keeps Needs you outside scrolling history with the split at the board midpoint', async () => {
  vi.mocked(workflow).mockResolvedValue(
    page(Array.from({ length: 100 }, (_, index) => event(index))),
  );
  await render();
  const control = separator();
  const needs = container.querySelector<HTMLElement>('.status-needs')!;
  expect(control.tabIndex).toBe(0);
  expect(control.getAttribute('aria-label')).toBe('Resize Needs you');
  expect(control.getAttribute('aria-orientation')).toBe('horizontal');
  expect(control.getAttribute('aria-controls')).toBe(needs.id);
  expect(control.getAttribute('aria-valuemin')).toBe('48');
  expect(control.getAttribute('aria-valuemax')).toBe('666');
  expect(control.getAttribute('aria-valuenow')).toBe('383');
  expect(control.getAttribute('aria-valuetext')).toBe('383 pixels');
  expect(needs.style.height).toBe('383px');
  expect(60 + Number.parseFloat(needs.style.height) + 14 / 2).toBe(900 / 2);
  expect(localStorage.getItem(needsHeightKey)).toBeNull();
  expect(needs.nextElementSibling).toBe(control);
  expect(control.nextElementSibling?.contains(history())).toBe(true);
  expect(history().contains(needs)).toBe(false);
  await scrollTo(1000);
  expect(needs.style.height).toBe('383px');
  expect(needs.scrollTop).toBe(0);
});

it('keeps Needs you at the midpoint while its content changes until a height is set, then keeps that height exactly', async () => {
  needsContentHeight = 20;
  await render();
  const needs = container.querySelector<HTMLElement>('.status-needs')!;
  expect(needs.style.height).toBe('383px');
  expect(separator().getAttribute('aria-valuenow')).toBe('383');
  for (const content of [120, 20, 900]) {
    needsContentHeight = content;
    await act(async () => {
      for (const resize of resizeCallbacks) resize();
    });
    expect(needs.style.height).toBe('383px');
  }
  expect(localStorage.getItem(needsHeightKey)).toBeNull();
  await act(async () => separator().focus());
  await key('ArrowUp');
  expect(needs.style.height).toBe('367px');
  await key('ArrowDown');
  await key('ArrowDown');
  expect(needs.style.height).toBe('399px');
  expect(separator().getAttribute('aria-valuenow')).toBe('399');
  expect(localStorage.getItem(needsHeightKey)).toBe('399');
  const control = separator();
  control.setPointerCapture = vi.fn();
  control.hasPointerCapture = vi.fn().mockReturnValue(true);
  control.releasePointerCapture = vi.fn();
  await pointer('pointerdown', 0);
  await pointer('pointermove', 100);
  await pointer('pointerup', 100);
  expect(needs.style.height).toBe('499px');
  expect(localStorage.getItem(needsHeightKey)).toBe('499');
  needsContentHeight = 20;
  await act(async () => {
    for (const resize of resizeCallbacks) resize();
  });
  expect(needs.style.height).toBe('499px');
  await act(async () => separator().dispatchEvent(new MouseEvent('dblclick', { bubbles: true })));
  expect(needs.style.height).toBe('383px');
  expect(localStorage.getItem(needsHeightKey)).toBeNull();
});

it('resizes with arrows and Home/End, persists it, and restores automatic midpoint on reset', async () => {
  await render();
  await act(async () => separator().focus());
  await key('ArrowUp');
  expect(separator().getAttribute('aria-valuenow')).toBe('367');
  await key('ArrowDown');
  expect(separator().getAttribute('aria-valuenow')).toBe('383');
  await key('Home');
  await key('ArrowUp');
  expect(separator().getAttribute('aria-valuenow')).toBe('48');
  await key('End');
  await key('ArrowDown');
  expect(separator().getAttribute('aria-valuenow')).toBe('666');
  expect(container.querySelector<HTMLElement>('.status-needs')?.style.height).toBe('666px');
  expect(localStorage.getItem(needsHeightKey)).toBe('666');
  await act(async () => root.unmount());
  root = createRoot(container);
  await render();
  expect(separator().getAttribute('aria-valuenow')).toBe('666');
  await act(async () => separator().dispatchEvent(new MouseEvent('dblclick', { bubbles: true })));
  expect(separator().getAttribute('aria-valuenow')).toBe('383');
  expect(localStorage.getItem(needsHeightKey)).toBeNull();
  await act(async () => root.unmount());
  root = createRoot(container);
  await render();
  expect(separator().getAttribute('aria-valuenow')).toBe('383');
});

it.each([
  ['-20', '48', '48'],
  ['900', '666', '900'],
  ['not-a-number', '383', null],
  ['Infinity', '383', null],
])('clamps or rejects saved split height %s', async (saved, expected, stored) => {
  localStorage.setItem(needsHeightKey, saved!);
  await render();
  expect(separator().getAttribute('aria-valuenow')).toBe(expected);
  expect(localStorage.getItem(needsHeightKey)).toBe(stored);
});

it('bounds the split to the available viewport without overwriting the saved position', async () => {
  await render();
  const split = container.querySelector<HTMLElement>('.status-split')!;
  await act(async () => {
    Object.defineProperty(split, 'clientHeight', { value: 400, configurable: true });
    for (const resize of resizeCallbacks) resize();
  });
  expect(separator().getAttribute('aria-valuemax')).toBe('226');
  await key('End', separator());
  expect(separator().getAttribute('aria-valuenow')).toBe('226');
  await act(async () => {
    Object.defineProperty(split, 'clientHeight', { value: 200, configurable: true });
    for (const resize of resizeCallbacks) resize();
  });
  expect(separator().getAttribute('aria-valuemax')).toBe('48');
  expect(separator().getAttribute('aria-valuenow')).toBe('48');
  expect(container.querySelector<HTMLElement>('.status-needs')?.style.height).toBe('48px');
  expect(localStorage.getItem(needsHeightKey)).toBe('226');
  await act(async () => {
    Object.defineProperty(split, 'clientHeight', { value: 1000, configurable: true });
    for (const resize of resizeCallbacks) resize();
  });
  expect(separator().getAttribute('aria-valuemax')).toBe('826');
  expect(separator().getAttribute('aria-valuenow')).toBe('226');
  await key('End', separator());
  expect(separator().getAttribute('aria-valuenow')).toBe('826');
});

it('captures pointer drags, clamps their height, and stops resizing on release', async () => {
  await render();
  const control = separator();
  control.setPointerCapture = vi.fn();
  control.hasPointerCapture = vi.fn().mockReturnValue(true);
  control.releasePointerCapture = vi.fn();
  await pointer('pointerdown', 200, 2);
  await pointer('pointermove', 300);
  expect(control.setPointerCapture).not.toHaveBeenCalled();
  expect(control.getAttribute('aria-valuenow')).toBe('383');
  await pointer('pointerdown', 200);
  expect(control.setPointerCapture).toHaveBeenCalledWith(7);
  expect(document.activeElement).toBe(control);
  await pointer('pointermove', 280);
  expect(control.getAttribute('aria-valuenow')).toBe('463');
  await pointer('pointermove', 1000);
  expect(control.getAttribute('aria-valuenow')).toBe('666');
  await pointer('pointermove', -1000);
  expect(control.getAttribute('aria-valuenow')).toBe('48');
  await pointer('pointerup', -1000);
  expect(control.releasePointerCapture).toHaveBeenCalledWith(7);
  await pointer('pointermove', 400);
  expect(control.getAttribute('aria-valuenow')).toBe('48');
  expect(localStorage.getItem(needsHeightKey)).toBe('48');
});

it.each(['pointercancel', 'lostpointercapture'])('ends split dragging on %s', async (endEvent) => {
  await render();
  separator().setPointerCapture = vi.fn();
  await pointer('pointerdown', 200);
  await pointer('pointermove', 240);
  expect(separator().getAttribute('aria-valuenow')).toBe('423');
  await pointer(endEvent, 240);
  await pointer('pointermove', 400);
  expect(separator().getAttribute('aria-valuenow')).toBe('423');
});

it.each([
  ['the newest row', 100 * 32 - 480],
  ['older history', 1000],
])('keeps the bottom edge fixed while resizing over %s', async (_, top) => {
  vi.mocked(workflow).mockResolvedValue(
    page(Array.from({ length: 100 }, (_, index) => event(index))),
  );
  await render();
  const viewport = history();
  let height = 480;
  Object.defineProperty(viewport, 'clientHeight', { get: () => height, configurable: true });
  Object.defineProperty(viewport, 'scrollHeight', { value: 100 * 32, configurable: true });
  await scrollTo(top);
  const gap = 100 * 32 - top - 480;
  for (const next of [300, 640, 480]) {
    await act(async () => {
      height = next;
      for (const resize of resizeCallbacks) resize();
      expect(viewport.scrollTop).toBe(100 * 32 - next - gap);
    });
    expect(viewport.scrollTop).toBe(100 * 32 - next - gap);
  }
});

it.each([
  [480, 300, 480],
  [undefined, 480, 480],
  [219, 249, 249],
  [219, 300, 249],
])(
  'keeps a restored row at its saved offset from height %j through heights %j and %j',
  async (saved, initial, settled) => {
    vi.mocked(workflow).mockResolvedValue(
      page(Array.from({ length: 100 }, (_, index) => event(index))),
    );
    let height = initial;
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockImplementation(function (
      this: HTMLElement,
    ) {
      if (this.classList.contains('status-split')) return 840;
      return this.classList.contains('status-history') ? height : 0;
    });
    vi.spyOn(Element.prototype, 'scrollHeight', 'get').mockImplementation(function (this: Element) {
      return this.classList.contains('status-history') ? 100 * 32 : 0;
    });
    const entry = {
      location: {},
      view: { status: { id: event(50).id, offset: -8, top: 0, height: saved, needsTop: 0 } },
    };
    await act(async () =>
      root.render(
        <NavigationContext.Provider value={{ history: {} as Navigation, entry }}>
          <StatusBoard
            needs={[]}
            threads={[]}
            warps={[]}
            openThread={openThread}
            filesOf={() => ({ host: null, openDocument: vi.fn() })}
            openEvent={openEvent}
            openWarp={openWarp}
            openMilestone={openMilestone}
            fail={fail}
          />
        </NavigationContext.Provider>,
      ),
    );
    const offset = () =>
      Number.parseFloat(rows().find((row) => row.dataset.statusId === event(50).id)!.style.top) -
      history().scrollTop;
    expect(offset()).toBe(-8);
    await act(async () => {
      height = settled;
      for (const resize of resizeCallbacks) resize();
    });
    expect(offset()).toBe(-8);
    await scrollTo(history().scrollTop + 64);
    await act(async () => {
      height = settled - 100;
      for (const resize of resizeCallbacks) resize();
    });
    expect(offset()).not.toBe(-8 - 64);
  },
);

it.each([1, 40])(
  'restores bottom-follow with %i rows until the user scrolls upward',
  async (count) => {
    vi.useFakeTimers();
    let events = Array.from({ length: count }, (_, index) => event(index));
    vi.mocked(workflow).mockImplementation(async () => page(events));
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockImplementation(function (
      this: HTMLElement,
    ) {
      if (this.classList.contains('status-split')) return 840;
      return this.classList.contains('status-history') ? 480 : 0;
    });
    vi.spyOn(Element.prototype, 'scrollHeight', 'get').mockImplementation(function (this: Element) {
      return this.classList.contains('status-history') ? Math.max(480, events.length * 32) : 0;
    });
    const entry = {
      location: {},
      view: {
        status: { id: event(0).id, offset: 0, top: 0, height: 480, needsTop: 0, pinned: true },
      },
    };
    await act(async () =>
      root.render(
        <NavigationContext.Provider value={{ history: {} as Navigation, entry }}>
          <StatusBoard
            needs={[]}
            threads={[]}
            warps={[]}
            openThread={openThread}
            filesOf={() => ({ host: null, openDocument: vi.fn() })}
            openEvent={openEvent}
            openWarp={openWarp}
            openMilestone={openMilestone}
            fail={fail}
          />
        </NavigationContext.Provider>,
      ),
    );
    expect(history().scrollTop).toBe(Math.max(0, count * 32 - 480));
    events = [...Array.from({ length: 60 }, (_, index) => event(-60 + index)), ...events];
    emit('river-pilot-needs-human', []);
    await tick();
    expect(history().scrollTop).toBe(events.length * 32 - 480);
    expect(rows().at(-1)?.dataset.statusId).toBe(event(-60).id);

    await scrollTo(320);
    events = [event(-61), ...events];
    emit('river-pilot-needs-human', []);
    await tick();
    expect(history().scrollTop).toBe(320);
  },
);

it('keeps the bottom edge fixed in the commit that resizes the viewport', async () => {
  vi.mocked(workflow).mockResolvedValue(
    page(Array.from({ length: 100 }, (_, index) => event(index))),
  );
  await render();
  const viewport = history();
  let height = 480;
  Object.defineProperty(viewport, 'clientHeight', { get: () => height, configurable: true });
  Object.defineProperty(viewport, 'scrollHeight', { value: 100 * 32, configurable: true });
  await act(async () => {
    for (const resize of resizeCallbacks) resize();
  });
  await scrollTo(1000);
  const gap = 100 * 32 - 1000 - 480;
  height = 300;
  await render({ needs: [] });
  expect(viewport.scrollTop).toBe(100 * 32 - 300 - gap);
});

it('keeps a restored row at its saved offset while a taller transient viewport settles', async () => {
  vi.mocked(workflow).mockResolvedValue(
    page(Array.from({ length: 100 }, (_, index) => event(index))),
  );
  let height = 1200;
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockImplementation(function (
    this: HTMLElement,
  ) {
    if (this.classList.contains('status-split')) return 840;
    return this.classList.contains('status-history') ? height : 0;
  });
  vi.spyOn(Element.prototype, 'scrollHeight', 'get').mockImplementation(function (this: Element) {
    return this.classList.contains('status-history') ? 100 * 32 : 0;
  });
  const tops = new WeakMap<Element, number>();
  const scrolled = new Set<Element>();
  vi.spyOn(Element.prototype, 'scrollTop', 'get').mockImplementation(function (this: Element) {
    return tops.get(this) ?? 0;
  });
  vi.spyOn(Element.prototype, 'scrollTop', 'set').mockImplementation(function (
    this: Element,
    value: number,
  ) {
    const max = Math.max(0, this.scrollHeight - this.clientHeight);
    const next = Math.min(max, Math.max(0, value));
    if (next === (tops.get(this) ?? 0)) return;
    tops.set(this, next);
    scrolled.add(this);
  });
  const flushScrolls = () =>
    act(async () => {
      for (const element of [...scrolled]) {
        scrolled.delete(element);
        element.dispatchEvent(new Event('scroll'));
      }
    });
  const saved = event(97).id;
  const entry = {
    location: {},
    view: { status: { id: saved, offset: -8, top: 0, height: 300, needsTop: 0 } },
  };
  await act(async () =>
    root.render(
      <NavigationContext.Provider value={{ history: {} as Navigation, entry }}>
        <StatusBoard
          needs={[]}
          threads={[]}
          warps={[]}
          openThread={openThread}
          filesOf={() => ({ host: null, openDocument: vi.fn() })}
          openEvent={openEvent}
          openWarp={openWarp}
          openMilestone={openMilestone}
          fail={fail}
        />
      </NavigationContext.Provider>,
    ),
  );
  await flushScrolls();
  const top = Number.parseFloat(rows().find((row) => row.dataset.statusId === saved)!.style.top);
  expect(top + 8 + 300).toBeLessThan(1200);
  expect(history().scrollTop).toBe(top + 8);
  await act(async () => {
    height = 300;
    for (const resize of resizeCallbacks) resize();
  });
  await flushScrolls();
  expect(history().scrollTop).toBe(top + 8);
});

it('opens the real milestone from another thread and saves against its owner and revision', async () => {
  const milestone = {
    id: 'result',
    threadId: 'owner',
    title: 'Measured result',
    area: 'River Pilot',
    kind: 'benchmark' as const,
    state: 'completed' as const,
    evidence: ['sample.json'],
    revision: 4,
    at: '2026-10-20T12:00:00Z',
  };
  vi.mocked(workflow).mockImplementation(async (threadId, operation) => {
    if (operation === 'status_activity')
      return page([
        event(0, {
          kind: 'milestone',
          parts: [
            actor,
            { kind: 'text', label: 'recorded' },
            { kind: 'text', target: 'milestone', id: 'result', threadId: 'owner', label: 'Result' },
          ],
        }),
      ]);
    if (operation === 'details') {
      expect(threadId).toBe('owner');
      return { milestones: [milestone] } as ThreadDetails;
    }
    return {};
  });
  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={null}
        config={defaultConfig}
        warps={[]}
        threads={[]}
        reveal={vi.fn()}
        openPalette={vi.fn()}
        fail={fail}
        select={openThread}
        dates={{ from: '', to: '' }}
        setDates={vi.fn()}
      />,
    ),
  );
  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('.workspace-empty button[aria-label="Status board"]')!
      .click(),
  );
  await click('[data-link-kind="milestone"]');
  const title = container.querySelector<HTMLInputElement>('[aria-label="Milestone title"]')!;
  expect(title.value).toBe('Measured result');
  expect(
    container.querySelector<HTMLTextAreaElement>('[aria-label="Milestone evidence"]')?.value,
  ).toBe('sample.json');
  await act(async () =>
    title.closest('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })),
  );
  expect(workflow).toHaveBeenLastCalledWith('owner', 'milestone', milestone);
  expect(container.querySelector('[aria-label="Milestone title"]')).toBeNull();
  expect(fail).not.toHaveBeenCalled();
});

it('reopens live history from the previous load and refreshes it without a loading state', async () => {
  vi.mocked(workflow).mockResolvedValue(page([event(2), event(1)], cursor));
  await render();
  expect(rows().map((row) => row.dataset.statusId)).toEqual(['journal:9998', 'journal:9999']);
  await act(async () => root.unmount());
  root = createRoot(container);

  let release!: (report: StatusActivity) => void;
  vi.mocked(workflow).mockReturnValue(new Promise((resolve) => (release = resolve)));
  await render();
  expect(rows().map((row) => row.dataset.statusId)).toEqual(['journal:9998', 'journal:9999']);
  expect(container.textContent).not.toContain('Loading history');
  expect(more()).toBe(true);

  await act(async () => release(page([event(3), event(2), event(1)], cursor)));
  expect(rows().map((row) => row.dataset.statusId)).toEqual([
    'journal:9997',
    'journal:9998',
    'journal:9999',
  ]);
});

it("shows this host's page at once, then every host's totals, an unreachable host in its Hosts row and a rate-limited tooltip", async () => {
  vi.useFakeTimers();
  let answer: (page: StatusActivity) => void = () => {};
  const local = event(1, { id: 'journal:1', kind: 'milestone', parts: presentations.milestone });
  const reply = event(0, {
    id: 'journal:2',
    cursor: { ...event(0).cursor, id: 2 },
    kind: 'reply',
    parts: presentations.reply,
  });
  vi.mocked(workflow).mockImplementation((_thread, operation, input) => {
    expect(operation).toBe('status_activity');
    if ((input as { local?: boolean }).local) return Promise.resolve(page([local]));
    return new Promise((resolve) => (answer = resolve as typeof answer));
  });
  await render({
    threads: [{ id: 'away', host: 'mini', status: 'idle', placement: 'active' }] as Thread[],
  });
  const hostRows = () => [
    ...container.querySelectorAll<HTMLTableRowElement>('.hosts-block tr[data-host]'),
  ];
  const before = hostRows();
  const strip = container.querySelector('.status-stats');
  expect(strip?.querySelector('[data-stat="prs-open"] .status-stat-value')?.textContent).toBe('');
  expect(rows()).toHaveLength(0);
  await act(async () => vi.advanceTimersByTimeAsync(150));
  expect(rows().map((row) => row.dataset.statusId)).toEqual(['journal:1']);
  const parts = container.querySelectorAll('.status-stats *').length;
  await act(async () =>
    answer({
      events: [reply, local],
      before: null,
      stats: {
        ...stats,
        prs: {
          ...stats.prs,
          rateLimited: 2,
        },
      },
      unreachable: [{ name: 'mac-mini', host: 'mini', error: 'mac-mini is offline' }],
    }),
  );
  expect(rows().map((row) => row.dataset.statusId)).toEqual(['journal:1', 'journal:2']);
  expect(container.textContent).toContain('replied');
  expect(container.querySelector('[aria-label="9 Open PRs"]')?.getAttribute('title')).toBe(
    'GitHub rate-limited',
  );
  expect(container.querySelectorAll('.status-stats *')).toHaveLength(parts);
  const row = container.querySelector<HTMLTableRowElement>('.hosts-block tr[data-host="mini"]')!;
  expect(row.classList.contains('down')).toBe(true);
  expect([...row.children].map((cell) => cell.textContent).slice(0, 2)).toEqual([
    'mini',
    'unreachable',
  ]);
  expect((row.children[1] as HTMLElement).title).toBe('mac-mini is offline');
  expect(hostRows().length).toBe(before.length);
  expect(hostRows().every((row, index) => row === before[index])).toBe(true);
  expect(container.querySelector('.status-stats')).toBe(strip);
});

it("tells a host list outside the board, such as the status bar's, when a page names an unreachable host", async () => {
  vi.useFakeTimers();
  let answer: (page: StatusActivity) => void = () => {};
  vi.mocked(workflow).mockImplementation((_thread, _operation, input) => {
    if ((input as { local?: boolean }).local) return Promise.resolve(page([]));
    return new Promise((resolve) => (answer = resolve as typeof answer));
  });
  function Probe() {
    return <>{(useStatusUnreachable() ?? []).map((host) => host.error).join()}</>;
  }
  const outside = document.createElement('div');
  const probe = createRoot(outside);
  await act(async () => probe.render(<Probe />));
  await render();
  expect(outside.textContent).toBe('');
  await act(async () =>
    answer({
      events: [],
      before: null,
      stats,
      unreachable: [{ name: 'mac-mini', host: 'mini', error: 'mac-mini is offline' }],
    }),
  );
  expect(outside.textContent).toBe('mac-mini is offline');
  await act(async () => probe.unmount());
});

it("keeps an unreachable host's rows when a refresh returns none and more to load", async () => {
  vi.useFakeTimers();
  const theirs = [1, 2].map((index) => event(index, { id: `vm:journal:${index}`, host: 'vm' }));
  const continues = { mac: null, vm: cursor };
  vi.mocked(workflow)
    .mockResolvedValueOnce({ ...page(theirs, cursor), cursor: continues })
    .mockResolvedValueOnce({
      ...page([], cursor),
      cursor: continues,
      unreachable: [{ name: 'vm-ada', host: 'vm', error: 'vm-ada is offline' }],
    });
  const shown = () => rows().map((element) => element.dataset.statusId);
  await render();
  const before = shown();
  expect(before).toHaveLength(2);
  await act(async () => row('threads'));
  await tick();
  expect(container.textContent).not.toContain('Could not load status history');
  expect(shown()).toEqual(before);
});

it("shows a linked host's newest rows by time, keeps them once shown, and shows a replica's question once", async () => {
  vi.useFakeTimers();
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 72, synced: true }],
  });
  const theirs = (index: number, patch: Partial<ActivityEvent> = {}) =>
    event(index, { id: `vm:journal:${index}`, host: 'vm', ...patch });
  const question = { kind: 'question' as const, itemId: 'q1', recordThreadId: 'worker' };
  const own = [event(1), event(3), event(4, question)];
  vi.mocked(workflow)
    .mockResolvedValueOnce({ ...page(own), peerEvents: [theirs(2), theirs(5, question)] })
    .mockResolvedValueOnce({
      ...page(own),
      unreachable: [{ name: 'vm-ada', host: 'vm', error: 'vm-ada answered too late' }],
    })
    .mockResolvedValueOnce({ ...page(own), peerEvents: [] });
  const shown = () => rows().map((element) => element.dataset.statusId);
  try {
    await render();
    expect(shown()).toEqual(['journal:9996', 'journal:9997', 'vm:journal:2', 'journal:9999']);
    await act(async () => row('threads'));
    await tick();
    expect(shown(), "a late host's rows stay").toEqual([
      'journal:9996',
      'journal:9997',
      'vm:journal:2',
      'journal:9999',
    ]);
    await act(async () => row('threads'));
    await tick();
    expect(shown(), "a host's rows stay when it sends none").toEqual([
      'journal:9996',
      'journal:9997',
      'vm:journal:2',
      'journal:9999',
    ]);
  } finally {
    setHostsForTest({});
  }
});
