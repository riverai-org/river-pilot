// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, onTestFinished, vi } from 'vitest';
import { workflow } from '../src/api';
import { report } from '../src/report';
import { Analytics } from '../src/Analytics';
import {
  analyticsQuery,
  bucketFits,
  bucketStart,
  evict,
  joinSeries,
  mergeRead,
  nextEdge,
  type Page,
  pageStart,
  partMax,
  rangeQuery,
  readEnd,
  toLive,
  track,
  withEarlier,
} from '../src/analyticsSeries';
import { setHostsForTest } from '../src/hosts';
import { rowsStore } from '../src/rows';
import type { AnalyticsGroup, AnalyticsSeries, Thread, Warp } from '../src/types';

vi.mock('../src/api', () => ({ workflow: vi.fn() }));
vi.mock('../src/report', () => ({ report: vi.fn() }));

const warps: Warp[] = [
  { id: 'w-build', name: 'Build', color: 0 },
  { id: 'w-docs', name: 'Docs', color: 5 },
];

const zeros = (count: number) => new Array<number>(count).fill(0);

function group(
  warp: string | null,
  subagent: boolean,
  count: number,
  values: Partial<AnalyticsGroup>,
): AnalyticsGroup {
  return {
    warp,
    subagent,
    sampling: zeros(count),
    input: zeros(count),
    cachedInput: zeros(count),
    cacheWrite: zeros(count),
    output: zeros(count),
    ...values,
  };
}

/** A series for whatever window the page asks for, with data in its last two buckets. */
function seriesFor(input: {
  from: string;
  to: string;
  bucket: number;
  starts?: string[];
}): AnalyticsSeries {
  const count =
    input.starts?.length ??
    Math.ceil((Date.parse(input.to) - Date.parse(input.from)) / (input.bucket * 1000));
  const last = (a: number, b: number) => [...zeros(count), a, b].slice(-count);
  return {
    from: input.from,
    to: input.to,
    bucket: input.bucket,
    count,
    groups: [
      group('w-build', false, count, {
        sampling: last(1.5, 2),
        input: last(100, 200),
        output: last(10, 20),
      }),
      group('w-docs', true, count, { sampling: last(0.5, 1), cachedInput: last(1000, 0) }),
      group(null, false, count, { sampling: last(0, 0.25) }),
      group('w-deleted', false, count, { sampling: last(0.25, 0) }),
    ],
    peaks: { all: last(3, 4), topLevel: last(2, 3), subagent: last(1, 2) },
    today: {
      topLevel: { tokens: 1_234_567, seconds: 7_200 },
      subagent: { tokens: 1_000, seconds: 1_800 },
    },
    inFlight: { topLevel: 2, subagent: 1 },
  };
}

let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  vi.useFakeTimers({ now: new Date('2026-11-05T15:07:00') });
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  localStorage.clear();
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) =>
    seriesFor(input as { from: string; to: string; bucket: number }),
  );
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  setHostsForTest({ hosts: [] });
  container.remove();
  vi.mocked(workflow).mockReset();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

async function render(active = true) {
  await act(async () => root.render(<Analytics warps={warps} active={active} />));
}

const radio = (group: string, label: string) =>
  [
    ...container.querySelectorAll<HTMLButtonElement>(
      `[role="radiogroup"][aria-label="${group}"] [role="radio"]`,
    ),
  ].find((button) => button.textContent === label)!;

async function pick(group: string, label: string) {
  await act(async () => radio(group, label).click());
}

const stat = (id: string) =>
  container.querySelector(`[data-stat="${id}"] strong`)?.textContent ?? '';

const layers = (chart: string) => [
  ...new Set(
    [...container.querySelectorAll(`section[aria-label="${chart}"] rect[data-layer]`)].map((rect) =>
      rect.getAttribute('data-layer'),
    ),
  ),
];

const lastQuery = () => vi.mocked(workflow).mock.lastCall![2] as ReturnType<typeof analyticsQuery>;

it('asks the daemon for the default window and shows the summary', async () => {
  await render();
  expect(workflow).toHaveBeenCalledWith('', 'analytics', {
    ...analyticsQuery('24h', 900, Date.now()),
    hosts: false,
    latency: true,
  });
  expect(container.querySelector('[role="radiogroup"][aria-label="Hosts"]')).toBeNull();
  expect(radio('Window', '24h').getAttribute('aria-checked')).toBe('true');
  expect(radio('Bucket', '15m').getAttribute('aria-checked')).toBe('true');
  expect(stat('peak')).toBe('4');
  expect(stat('now')).toBe('3');
  expect(stat('tokens-today')).toBe('1.24M');
  expect(stat('hours-today')).toBe('2.5h');
  // A host without web search analytics shows no searches section.
  expect(stat('searches-today')).toBe('–');
  expect(stat('median-ttft')).toBe('–');
  expect(container.querySelector('section[aria-label="Web searches"]')).toBeNull();
  expect(container.querySelector('section[aria-label="Model latency"]')!.textContent).toContain(
    'without model latency analytics',
  );
});

it('charts web searches by warp, lists the threads that searched most, and opens one', async () => {
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    const series = seriesFor(input as { from: string; to: string; bucket: number });
    const last = (a: number, b: number) => [...zeros(series.count - 2), a, b];
    series.groups[0].searches = last(3, 4);
    series.groups[1].searches = last(0, 2);
    // The no-warp group came from a host without searches: no field at all.
    series.webSearch = {
      today: { topLevel: 8, subagent: 2 },
      quota: { used: 12, limit: 10_000 },
      threads: [
        {
          thread: 't-lead',
          title: 'Old title',
          warp: 'w-build',
          subagent: false,
          count: 7,
          last: '2026-11-05T15:05:00.000Z',
        },
        {
          thread: 't-child',
          title: 'Child',
          warp: 'w-docs',
          subagent: true,
          count: 2,
          last: '2026-11-05T15:06:00.000Z',
        },
        {
          thread: 't-gone',
          title: 'Archived thread',
          warp: null,
          subagent: false,
          count: 1,
          last: '2026-11-05T14:00:00.000Z',
        },
      ],
      missing: ['old-host'],
    };
    return series;
  });
  const openThread = vi.fn();
  const threads = [
    { id: 't-lead', title: 'Lead' },
    { id: 't-child', title: 'Child' },
  ] as unknown as Thread[];
  await act(async () =>
    root.render(<Analytics warps={warps} threads={threads} active openThread={openThread} />),
  );
  expect(stat('searches-today')).toBe('10');
  // The limit compares each host's own count, which need not match today's.
  expect(
    container.querySelector('section[aria-label="Web searches"] [data-quota]')!.textContent,
  ).toBe(`· 12 of ${(10_000).toLocaleString()} Serper daily limit used`);
  expect(layers('Web searches')).toEqual(['w-build', 'w-docs']);
  const rows = () =>
    [...container.querySelectorAll('table[aria-label="Web searches by thread"] tbody tr')].map(
      (row) => [...row.querySelectorAll('td')].slice(0, 2).map((cell) => cell.textContent),
    );
  // Live titles win over the daemon's; a thread this window lacks keeps its own.
  expect(rows()).toEqual([
    ['Lead', '7'],
    ['Child', '2'],
    ['Archived thread', '1'],
  ]);
  const swatch = container.querySelector('tr[data-thread="t-lead"] .analytics-swatch')!;
  expect(swatch.getAttribute('style')).toContain('var(--warp-0)');
  const link = (id: string) =>
    container.querySelector<HTMLButtonElement>(`tr[data-thread="${id}"] button`)!;
  await act(async () => link('t-lead').click());
  expect(openThread).toHaveBeenCalledWith('t-lead');
  expect(link('t-gone').disabled).toBe(true);
  expect(container.querySelector('section[aria-label="Web searches"]')!.textContent).toContain(
    'Not counted: old-host',
  );

  await pick('Threads', 'Subagents');
  expect(stat('searches-today')).toBe('2');
  expect(layers('Web searches')).toEqual(['w-docs']);
  expect(rows()).toEqual([['Child', '2']]);
});

it('says when a window has no web searches', async () => {
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => ({
    ...seriesFor(input as { from: string; to: string; bucket: number }),
    webSearch: {
      today: { topLevel: 0, subagent: 0 },
      quota: { used: 0, limit: 10_000 },
      threads: [],
    },
  }));
  await render();
  expect(stat('searches-today')).toBe('0');
  const section = container.querySelector('section[aria-label="Web searches"]')!;
  expect(section.textContent).toContain('No web searches in 24h');
  expect(section.querySelector('table')).toBeNull();
});

it('stacks sampling threads by warp in sidebar order with its color, unknown warps as no warp', async () => {
  await render();
  expect(layers('Parallel sampling threads')).toEqual(['w-build', 'w-docs', 'none']);
  const build = container.querySelector('rect[data-layer="w-build"]')!;
  expect(build.getAttribute('fill')).toBe('var(--warp-0)');
  const legend = (label: string) =>
    [...container.querySelectorAll(`.analytics-legend[aria-label="${label}"] li`)].map(
      (item) => item.textContent,
    );
  expect(legend('Warps')).toEqual(['Build', 'Docs', 'No warp', 'Peak']);
  expect(legend('Token types')).toEqual(['Input', 'Cached input', 'Output']);
  expect(container.querySelector('.analytics-peak')).not.toBeNull();
});

it('switches buckets and windows, and never asks for a bucket the window cannot hold', async () => {
  await render();
  await pick('Bucket', '5m');
  expect(lastQuery().bucket).toBe(300);
  await pick('Bucket', '1h');
  expect(lastQuery().bucket).toBe(3600);
  await pick('Bucket', '5m');
  await pick('Window', '30d');
  // 30 days of 5-minute buckets is past the daemon's cap: the page moves to 15m.
  expect(lastQuery().bucket).toBe(900);
  expect(Date.parse(lastQuery().to) - Date.parse(lastQuery().from)).toBeLessThanOrEqual(
    30 * 86_400_000,
  );
  expect(radio('Bucket', '5m').disabled).toBe(true);
  expect(radio('Bucket', '15m').getAttribute('aria-checked')).toBe('true');
  await pick('Window', '6h');
  expect(radio('Bucket', '1d').disabled).toBe(true);
  expect(JSON.parse(localStorage.getItem('river-pilot-analytics-view')!)).toMatchObject({
    window: '6h',
    bucket: 900,
  });
});

it('filters to top-level or subagent threads', async () => {
  await render();
  await pick('Threads', 'Subagents');
  expect(layers('Parallel sampling threads')).toEqual(['w-docs']);
  expect(stat('peak')).toBe('2');
  expect(stat('now')).toBe('1');
  expect(stat('tokens-today')).toBe('1.00k');
  await pick('Threads', 'Top-level');
  expect(layers('Parallel sampling threads')).toEqual(['w-build', 'none']);
  expect(stat('peak')).toBe('3');
});

it('shows tokens by type or by warp', async () => {
  await render();
  expect(layers('Tokens')).toEqual(['input', 'cachedInput', 'output']);
  await pick('Token view', 'By warp');
  expect(layers('Tokens')).toEqual(['w-build', 'w-docs']);
  expect(
    [...container.querySelectorAll('section[aria-label="Tokens"] .analytics-legend li')].map(
      (item) => item.textContent,
    ),
  ).toEqual(['Build', 'Docs']);
});

it('names each warp and its value when hovering a bucket', async () => {
  await render();
  const scroller = container.querySelector<HTMLElement>(
    'section[aria-label="Parallel sampling threads"] .analytics-scroll',
  )!;
  const bar = Number(
    container
      .querySelector('section[aria-label="Parallel sampling threads"] rect[data-layer]')!
      .getAttribute('width'),
  );
  const count = container.querySelectorAll(
    'section[aria-label="Parallel sampling threads"] g',
  ).length;
  expect(count).toBeGreaterThan(0);
  scroller.getBoundingClientRect = () => ({ left: 0 }) as DOMRect;
  const svgWidth = Number(scroller.querySelector('svg')!.getAttribute('width'));
  await act(async () =>
    scroller.dispatchEvent(
      new MouseEvent('mousemove', { bubbles: true, clientX: svgWidth - bar / 2 }),
    ),
  );
  const tooltip = container.querySelector('[role="tooltip"]')!.textContent;
  expect(tooltip).toContain('Peak 4');
  expect(tooltip).toContain('Build 2');
  expect(tooltip).toContain('Docs 1');
  expect(tooltip).toContain('No warp 0.3');
});

it('refreshes when a request leaves or a call finishes, at most once per interval, and only while shown', async () => {
  await render();
  const calls = () => vi.mocked(workflow).mock.calls.length;
  const before = calls();
  const event = (body: Record<string, unknown>) =>
    act(() => rowsStore.touched(['events'], ['t'], [{ threadId: 't', body }]));
  event({ kind: 'usage', estimated: true });
  await act(async () => vi.advanceTimersByTime(5_000));
  expect(calls()).toBe(before);
  event({ kind: 'context' });
  event({ kind: 'usage', estimated: false });
  await act(async () => vi.advanceTimersByTime(2_000));
  expect(calls()).toBe(before + 1);
  await render(false);
  event({ kind: 'context' });
  await act(async () => vi.advanceTimersByTime(5_000));
  expect(calls()).toBe(before + 1);
});

it('reads again at the next bucket edge after a failed read', async () => {
  vi.mocked(workflow).mockRejectedValueOnce(new Error('daemon restarting'));
  await render();
  expect(report).toHaveBeenCalled();
  const calls = vi.mocked(workflow).mock.calls.length;
  // The default bucket is 15 minutes; it is 15:07, so the next edge is 15:15.
  await act(async () => vi.advanceTimersByTime(8 * 60_000 + 3_000));
  expect(vi.mocked(workflow).mock.calls.length).toBe(calls + 1);
  expect(stat('peak')).toBe('4');
});

it('labels hourly buckets in a zone with a fractional offset', async () => {
  vi.stubEnv('TZ', 'Asia/Kolkata');
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(private callback: () => void) {}
      observe() {
        this.callback();
      }
      disconnect() {}
    },
  );
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', {
    configurable: true,
    get: () => 600,
  });
  try {
    localStorage.setItem(
      'river-pilot-analytics-view',
      JSON.stringify({ window: '24h', bucket: 3600, scope: 'all', tokens: 'type', hosts: 'all' }),
    );
    await render();
    const ticks = container.querySelectorAll(
      'section[aria-label="Parallel sampling threads"] .analytics-tick',
    );
    expect(ticks.length).toBeGreaterThan(1);
  } finally {
    delete (HTMLElement.prototype as { clientWidth?: number }).clientWidth;
    vi.unstubAllEnvs();
  }
});

it('keeps the last chart on screen while another window loads', async () => {
  await render();
  let resolve: (series: AnalyticsSeries) => void = () => {};
  vi.mocked(workflow).mockImplementationOnce(
    () => new Promise<AnalyticsSeries>((done) => (resolve = done)),
  );
  await pick('Window', '7d');
  expect(container.querySelector('.analytics')!.getAttribute('aria-busy')).toBe('true');
  expect(layers('Parallel sampling threads')).not.toEqual([]);
  await act(async () => resolve(seriesFor(lastQuery())));
  expect(container.querySelector('.analytics')!.getAttribute('aria-busy')).toBe('false');
});

it('adds linked hosts by default and names a host whose series is missing', async () => {
  setHostsForTest({ hosts: [{ id: 'vm', name: 'vm-alex', state: 'connected' }] });
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => ({
    ...seriesFor(input as { from: string; to: string; bucket: number }),
    ...((input as { hosts: boolean }).hosts
      ? {
          peaksSummed: true,
          hosts: [
            { host: 'mac', name: 'Mac', included: true },
            { host: 'vm', name: 'vm-alex', included: false, reason: 'vm-alex is offline' },
          ],
        }
      : {}),
  }));
  await render();
  expect(radio('Hosts', 'All hosts').getAttribute('aria-checked')).toBe('true');
  expect(lastQuery()).toMatchObject({ hosts: true });
  const note = container.querySelector('.analytics-note')!;
  expect(note.textContent).toContain('Mac, vm-alex (not included)');
  expect(note.querySelector('[data-host="vm"]')!.getAttribute('title')).toContain('offline');
  expect(container.textContent).toContain("peak line adds each host's peak");
  // A host dropping its link reads again, with no row change behind it.
  const before = vi.mocked(workflow).mock.calls.length;
  await act(async () =>
    setHostsForTest({ hosts: [{ id: 'vm', name: 'vm-alex', state: 'reconnecting' }] }),
  );
  expect(vi.mocked(workflow).mock.calls.length).toBe(before + 1);
  await act(async () =>
    setHostsForTest({
      hosts: [{ id: 'vm', name: 'vm-alex', state: 'reconnecting', rttMs: 40 }],
    }),
  );
  expect(vi.mocked(workflow).mock.calls.length).toBe(before + 1);
  await pick('Hosts', 'This host');
  expect(lastQuery()).toMatchObject({ hosts: false });
  expect(container.querySelector('.analytics-note')!.textContent).toContain("This host's threads");
});

it('names each local day as a bucket start across a clock change', () => {
  vi.stubEnv('TZ', 'America/Los_Angeles');
  // November 1, 2026 lasts 25 hours in Los Angeles.
  const now = new Date('2026-11-02T23:00:00-08:00').getTime();
  const query = analyticsQuery('6h', 86_400, now);
  expect(query.starts).toEqual([new Date('2026-11-02T00:00:00-08:00').toISOString()]);
  const week = analyticsQuery('7d', 86_400, now);
  const starts = week.starts!.map((start) => Date.parse(start));
  expect(starts[0]).toBe(Date.parse(week.from));
  const lengths = starts.slice(1).map((start, index) => (start - starts[index]) / 3_600_000);
  expect(lengths).toContain(25);
  for (const start of starts) expect(new Date(start).getHours()).toBe(0);
  expect(bucketStart(starts[0], 86_400, starts.length - 1)).toBe(starts.at(-1));
  const lateOnLongDay = new Date('2026-11-01T23:30:00-08:00').getTime();
  expect(nextEdge(86_400, lateOnLongDay)).toBe(new Date('2026-11-02T00:00:00-08:00').getTime());
  vi.unstubAllEnvs();
});

it('aligns windows to bucket edges and day buckets to local midnight', () => {
  const now = new Date('2026-11-05T15:07:00').getTime();
  const fiveMinutes = analyticsQuery('6h', 300, now);
  expect(Date.parse(fiveMinutes.from) % 300_000).toBe(0);
  expect(now - Date.parse(fiveMinutes.from)).toBeLessThanOrEqual(6 * 3_600_000);
  const days = analyticsQuery('30d', 86_400, now);
  expect(new Date(days.from).getHours()).toBe(0);
  expect(new Date(days.from).getMinutes()).toBe(0);
  expect(new Date(days.today).getDate()).toBe(5);
  expect(nextEdge(3_600, now)).toBe(new Date('2026-11-05T16:00:00').getTime());
  expect(bucketFits('7d', 300)).toBe(true);
  expect(bucketFits('30d', 300)).toBe(false);
  expect(bucketFits('6h', 86_400)).toBe(false);
});

it('joins earlier buckets before later ones and keeps the later summary', () => {
  const older = seriesFor({
    from: '2026-11-05T00:00:00.000Z',
    to: '2026-11-05T00:15:00.000Z',
    bucket: 300,
  });
  const newer = seriesFor({
    from: '2026-11-05T00:15:00.000Z',
    to: '2026-11-05T00:25:00.000Z',
    bucket: 300,
  });
  // A group only the older part has, one only the newer has, and a host
  // without searches.
  older.groups = [older.groups[0], group('w-old', false, 3, { input: [1, 2, 3] })];
  newer.groups = [newer.groups[0], group('w-new', true, 2, { searches: [4, 5] })];
  older.groups[0].searches = [7, 8, 9];
  newer.today.topLevel.tokens = 42;
  newer.first = '2026-09-01T00:00:00.000Z';
  const joined = joinSeries(older, newer);
  expect([joined.from, joined.to, joined.count]).toEqual([older.from, newer.to, 5]);
  const byWarp = (warp: string) => joined.groups.find((entry) => entry.warp === warp)!;
  expect(byWarp('w-build').input).toEqual([0, 100, 200, 100, 200]);
  expect(byWarp('w-build').searches).toEqual([7, 8, 9, 0, 0]);
  expect(byWarp('w-old').input).toEqual([1, 2, 3, 0, 0]);
  expect(byWarp('w-new').searches).toEqual([0, 0, 0, 4, 5]);
  expect(byWarp('w-new').sampling).toEqual([0, 0, 0, 0, 0]);
  expect(joined.peaks.all).toEqual([0, 3, 4, 3, 4]);
  expect(joined.today.topLevel.tokens).toBe(42);
  expect(joined.first).toBe(newer.first);
});

it('pages back by the window, day buckets by local days across a clock change', () => {
  vi.stubEnv('TZ', 'America/Los_Angeles');
  const from = new Date('2026-11-05T00:00:00-08:00').getTime();
  const week = pageStart('7d', 86_400, from);
  expect(week).toBe(new Date('2026-10-29T00:00:00-07:00').getTime());
  const query = rangeQuery(86_400, week, from, from);
  expect(query.starts).toHaveLength(7);
  for (const start of query.starts!) expect(new Date(start).getHours()).toBe(0);
  expect(query.to).toBe(new Date(from).toISOString());
  expect(withEarlier([], '7d', 86_400, from)).toEqual([{ from: week, to: from, count: 7 }]);
  expect(pageStart('24h', 900, from)).toBe(from - 86_400_000);
  expect(rangeQuery(900, from - 86_400_000, from, from)).toEqual({
    from: new Date(from - 86_400_000).toISOString(),
    to: new Date(from).toISOString(),
    bucket: 900,
    today: new Date(from).toISOString(),
  });
  expect(readEnd(300, from, from + 365 * 86_400_000)).toBe(from + 3_000 * 300_000);
  expect(readEnd(300, from, from + 600_000)).toBe(from + 600_000);
  vi.unstubAllEnvs();
});

const minutes = (count: number) => count * 60_000;
const read = (from: number, to: number, token = 'a'): Page => ({
  from,
  to,
  count: (to - from) / minutes(5),
  series: seriesFor({
    from: new Date(from).toISOString(),
    to: new Date(to).toISOString(),
    bucket: 300,
  }),
  token,
});

it('reaches the live window as it rolls on, a read at most a page at a time', () => {
  const page = read(0, minutes(60));
  // Rolled 15 minutes past a read page: a page after it.
  expect(toLive([page], 300, minutes(75), 12).slice(1)).toEqual([
    { from: minutes(60), to: minutes(75), count: 3 },
  ]);
  // Rolled a day past it: pages of at most 12 buckets.
  const day = toLive([page], 300, minutes(60 + 24 * 60), 12);
  expect(day).toHaveLength(1 + 24);
  expect(day.slice(1).every((entry) => entry.count === 12 && !entry.series)).toBe(true);
  // An unread newest page grows instead.
  expect(toLive([{ from: 0, to: minutes(60), count: 12 }], 300, minutes(70), 24)).toEqual([
    { from: 0, to: minutes(70), count: 14 },
  ]);
  expect(toLive([page], 300, minutes(60), 12)[0]).toBe(page);
});

it('lets go of pages far from the view and joins the small read pages it can', () => {
  const pages = [
    read(0, minutes(60)),
    read(minutes(60), minutes(120)),
    read(minutes(120), minutes(125)),
  ];
  const kept = evict(pages, minutes(60), minutes(200));
  expect(kept.map((page) => !!page.series)).toEqual([false, true, true]);
  expect(kept[0]).toEqual({ from: 0, to: minutes(60), count: 12 });
  expect(evict(kept, minutes(60), minutes(200))).toBe(kept);
  // The roll's one-bucket page joins the page before it within the limit,
  // not across tokens or past the limit.
  const joined = mergeRead(pages, 13);
  expect(joined.map((page) => [page.from, page.to])).toEqual([
    [0, minutes(60)],
    [minutes(60), minutes(125)],
  ]);
  expect(joined[1].series!.count).toBe(13);
  expect(mergeRead(pages, 12)).toBe(pages);
  expect(mergeRead([pages[1], { ...pages[2], token: 'b' }], 24)).toHaveLength(2);
});

it('stacks a track of read and unread parts, its layers in order and its scale from what is read', () => {
  const layers = (key: string, values: number[]) => [{ key, label: key, color: key, values }];
  const parts = [
    { start: 0, count: 2 },
    { start: 2, count: 2, layers: layers('w2', [1, 5]), max: partMax(layers('w2', [1, 5])) },
    {
      start: 4,
      count: 2,
      layers: [...layers('w1', [2, 0]), ...layers('w2', [1, 1])],
      line: [7, 0],
      max: partMax([...layers('w1', [2, 0]), ...layers('w2', [1, 1])], [7, 0]),
    },
  ];
  const chart = track(1_000, 300, 2, parts, ['w1', 'w2', 'none']);
  expect(chart.count).toBe(6);
  expect(chart.layers.map((layer) => layer.key)).toEqual(['w1', 'w2']);
  expect(chart.max).toBe(7);
});

/**
 * Every answer says the host's first request was made at `first`, and
 * charts are 600 pixels wide.
 */
function withHistory(first = '2026-09-05T08:00:00.000Z', history = () => 'h1') {
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', {
    configurable: true,
    get: () => 600,
  });
  onTestFinished(() => {
    delete (HTMLElement.prototype as { clientWidth?: number }).clientWidth;
  });
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => ({
    ...seriesFor(input as { from: string; to: string; bucket: number; starts?: string[] }),
    first,
    history: history(),
  }));
}

const queries = () =>
  vi.mocked(workflow).mock.calls.map((call) => call[2] as ReturnType<typeof analyticsQuery>);

const scrollers = () => [...container.querySelectorAll<HTMLElement>('.analytics-scroll')];

/** Scrolls the first chart to `left` of `content` pixels; the others follow. */
async function scrollCharts(left: number, content = 4_000) {
  for (const scroller of scrollers()) {
    Object.defineProperty(scroller, 'scrollWidth', { configurable: true, value: content });
    if (!Object.getOwnPropertyDescriptor(scroller, 'scrollLeft'))
      Object.defineProperty(scroller, 'scrollLeft', {
        configurable: true,
        writable: true,
        value: 0,
      });
  }
  scrollers()[0].scrollLeft = left;
  await act(async () => scrollers()[0].dispatchEvent(new Event('scroll')));
}

const drawnWidth = (name: string) =>
  Number(
    container
      .querySelector(`section[aria-label="${name}"] .analytics-scroll svg`)!
      .getAttribute('width'),
  );

/** Six hours to 15:07 start at 09:15, in 15-minute buckets 25 pixels wide. */
function sixHours() {
  localStorage.setItem(
    'river-pilot-analytics-view',
    JSON.stringify({ window: '6h', bucket: 900, scope: 'all', tokens: 'type', hosts: 'all' }),
  );
}

it('reads the page before the oldest bucket once the reader scrolls back near it', async () => {
  sixHours();
  withHistory();
  await render();
  const live = lastQuery();
  expect(drawnWidth('Tokens')).toBe(600);
  expect(container.querySelector('.analytics-earlier')?.textContent).toBe('Earlier');
  // Following the newest buckets, nothing earlier is read.
  const before = queries().length;
  await scrollCharts(3_400);
  expect(queries().length).toBe(before);
  // Scrolled back, the charts read the six hours before.
  await scrollCharts(100);
  expect(queries().at(-1)).toEqual({
    ...rangeQuery(900, Date.parse(live.from) - 6 * 3_600_000, Date.parse(live.from), Date.now()),
    hosts: false,
    latency: true,
  });
  expect(drawnWidth('Tokens')).toBe(1_200);
  expect(drawnWidth('Parallel sampling threads')).toBe(1_200);
  // Its bars are drawn, and the reader's place kept in every chart.
  expect(scrollers().map((scroller) => scroller.scrollLeft)).toEqual(scrollers().map(() => 700));
  expect(
    [...container.querySelectorAll('section[aria-label="Tokens"] rect[data-layer]')].some(
      (rect) => Number(rect.getAttribute('x')) < 600,
    ),
  ).toBe(true);
  // The summary stays the live window's.
  expect(stat('peak')).toBe('4');
});

it('stops at the first request and reads the buckets the live window rolled past', async () => {
  sixHours();
  withHistory(new Date('2026-11-05T05:00:00').toISOString());
  await render();
  const live = lastQuery();
  await scrollCharts(100);
  expect(queries().at(-1)!.to).toBe(live.from);
  expect(container.querySelector('.analytics-earlier')).toBeNull();
  const count = queries().length;
  await scrollCharts(0);
  expect(queries().length).toBe(count);

  // 15:15 rolls the window a bucket on: the live window shows at once, and
  // the bucket between is read after it.
  await act(async () => vi.advanceTimersByTime(8 * 60_000 + 3_000));
  const [rolled, gap] = queries().slice(-2);
  expect(Date.parse(rolled.from) - Date.parse(live.from)).toBe(900_000);
  expect([gap.from, gap.to]).toEqual([live.from, rolled.from]);
  // 24 earlier buckets, the one between, and the live 24.
  expect(drawnWidth('Tokens')).toBe(25 * 49);
});

it('reads the pages in view again when the history under them changes', async () => {
  sixHours();
  let token = 'h1';
  withHistory(undefined, () => token);
  await render();
  await scrollCharts(100);
  const page = queries().at(-1)!;
  const count = queries().length;
  // A thread moves warps: the live answer's history token changes.
  token = 'h2';
  await act(async () =>
    rowsStore.touched(['threads'], ['t'], [{ threadId: 't', body: { kind: 'status' } }]),
  );
  await act(async () => vi.advanceTimersByTime(2_000));
  const again = queries().slice(count);
  expect(again.some((query) => query.from === page.from && query.to === page.to)).toBe(true);
});

it('waits longer each time a page read fails', async () => {
  sixHours();
  withHistory();
  await render();
  const live = lastQuery();
  const fail = () =>
    vi.mocked(workflow).mockImplementationOnce(async () => {
      throw new Error('daemon restarting');
    });
  const reported = vi.mocked(report).mock.calls.length;
  fail();
  await scrollCharts(100);
  const reads = () => queries().filter((query) => query.to === live.from).length;
  expect(reads()).toBe(1);
  expect(vi.mocked(report).mock.calls.length).toBe(reported + 1);
  // No read again at once, nor before two seconds pass.
  await act(async () => vi.advanceTimersByTime(1_500));
  expect(reads()).toBe(1);
  fail();
  await act(async () => vi.advanceTimersByTime(600));
  expect(reads()).toBe(2);
  // Then four seconds.
  await act(async () => vi.advanceTimersByTime(3_500));
  expect(reads()).toBe(2);
  await act(async () => vi.advanceTimersByTime(600));
  expect(reads()).toBe(3);
  expect(drawnWidth('Tokens')).toBe(1_200);
});

it('keeps the buckets in view when the chart is resized scrolled back', async () => {
  sixHours();
  withHistory();
  const resized: (() => void)[] = [];
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(callback: () => void) {
        resized.push(callback);
      }
      observe() {}
      disconnect() {}
    },
  );
  await render();
  await scrollCharts(100);
  // Read and kept in place: 25-pixel buckets after the 72-pixel strip.
  expect(scrollers()[0].scrollLeft).toBe(700);
  const leftBucket = (scroller: HTMLElement, bar: number) =>
    Math.floor((scroller.scrollLeft - 72) / bar);
  const before = leftBucket(scrollers()[0], 25);
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', {
    configurable: true,
    get: () => 300,
  });
  await act(async () => resized.forEach((callback) => callback()));
  // Half as wide, buckets of 12.5 pixels: the same bucket at the left.
  expect(drawnWidth('Tokens')).toBe(600);
  for (const scroller of scrollers()) expect(leftBucket(scroller, 12.5)).toBe(before);
  const drawn = [
    ...container.querySelectorAll('section[aria-label="Tokens"] rect[data-layer]'),
  ].map((rect) => Number(rect.getAttribute('x')));
  const left = scrollers()[0].scrollLeft - 72;
  expect(drawn.some((x) => x >= left - 300 && x < left + 600)).toBe(true);
});

it('reads a page again, after a wait, when its answer counts other hosts than the live one', async () => {
  sixHours();
  let partial = true;
  withHistory();
  const answer = vi.mocked(workflow).getMockImplementation()!;
  vi.mocked(workflow).mockImplementation(async (thread, operation, input) => {
    const series = (await answer(thread, operation, input)) as AnalyticsSeries;
    const query = input as { from: string };
    const earlier = Date.parse(query.from) < Date.parse(analyticsQuery('6h', 900, Date.now()).from);
    return earlier && partial ? { ...series, history: 'h1-without-vm' } : series;
  });
  await render();
  const live = lastQuery();
  await scrollCharts(100);
  const reads = () => queries().filter((query) => query.to === live.from).length;
  expect(reads()).toBe(1);
  // Not again at once; again once the wait is over and the host is back.
  await act(async () => vi.advanceTimersByTime(1_000));
  expect(reads()).toBe(1);
  partial = false;
  await act(async () => vi.advanceTimersByTime(1_500));
  expect(reads()).toBe(2);
  await act(async () => vi.advanceTimersByTime(10_000));
  expect(reads()).toBe(2);
});

it('lets a scroll back win over a refresh that lands before its event', async () => {
  sixHours();
  withHistory();
  await render();
  for (const scroller of scrollers()) {
    Object.defineProperty(scroller, 'scrollWidth', { configurable: true, value: 4_000 });
    Object.defineProperty(scroller, 'scrollLeft', { configurable: true, writable: true, value: 0 });
  }
  // Follows the newest buckets: a refresh keeps it at the end.
  await act(async () =>
    rowsStore.touched(['events'], ['t'], [{ threadId: 't', body: { kind: 'context' } }]),
  );
  await act(async () => vi.advanceTimersByTime(2_000));
  expect(scrollers()[0].scrollLeft).toBe(4_000);
  // The reader scrolls back; two refreshes render before the scroll's event.
  scrollers()[0].scrollLeft = 100;
  for (let refresh = 0; refresh < 2; refresh++) {
    await act(async () =>
      rowsStore.touched(['events'], ['t'], [{ threadId: 't', body: { kind: 'context' } }]),
    );
    await act(async () => vi.advanceTimersByTime(2_000));
    expect(scrollers()[0].scrollLeft).toBe(100);
  }
  await act(async () => scrollers()[0].dispatchEvent(new Event('scroll')));
  expect(drawnWidth('Tokens')).toBe(1_200);
});

it('keeps a scroll back when another chart reports the end it was clamped to', async () => {
  sixHours();
  withHistory();
  await render();
  const [sampling, tokens] = scrollers();
  for (const scroller of scrollers()) {
    Object.defineProperty(scroller, 'scrollWidth', { configurable: true, value: 4_000 });
    Object.defineProperty(scroller, 'scrollLeft', {
      configurable: true,
      writable: true,
      value: 4_000,
    });
  }
  // The reader scrolls the tokens chart back; before its event, another
  // chart reports the end the browser clamped it to.
  tokens.scrollLeft = 100;
  await act(async () => sampling.dispatchEvent(new Event('scroll')));
  expect(tokens.scrollLeft).toBe(100);
  // Its event moves the others with it, and the page before joins.
  await act(async () => tokens.dispatchEvent(new Event('scroll')));
  expect(drawnWidth('Tokens')).toBe(1_200);
  expect(sampling.scrollLeft).toBe(tokens.scrollLeft);
});

it('renders Model latency bars, trend, sortable table, client-side filters, and older-peer notice', async () => {
  const hist = (values: number[], gamma = 1.02) => {
    const counts = new Map<number, number>();
    let min = Infinity;
    let max = 0;
    let sum = 0;
    for (const v of values) {
      min = Math.min(min, v);
      max = Math.max(max, v);
      sum += v;
      const bin = v === 0 ? 0 : Math.floor(Math.log(v) / Math.log(gamma)) + 1;
      counts.set(bin, (counts.get(bin) ?? 0) + 1);
    }
    return {
      count: values.length,
      min,
      max,
      sum,
      bins: [...counts.entries()].sort((a, b) => a[0] - b[0]) as [number, number][],
    };
  };

  setHostsForTest({
    hosts: [{ id: 'vm', name: 'vm-alex', state: 'connected' }],
  });
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    const base = seriesFor(input as { from: string; to: string; bucket: number });
    const lastBucket = base.count - 1;
    const prevBucket = Math.max(0, base.count - 2);
    base.hosts = [
      { host: 'mac', name: 'Mac', included: true },
      { host: 'vm', name: 'vm-alex', included: true },
      { host: 'old', name: 'old-box', included: true },
    ];
    base.latency = {
      summaryGamma: 1.02,
      bucketGamma: 1.05,
      missing: ['old-box'],
      legacyMissingEffort: 2,
      legacyMissingVisible: 3,
      summary: [
        {
          host: 'mac',
          provider: 'hosted',
          providerName: 'Hosted Gateway',
          route: 'gateway',
          model: 'claude-opus-4-6',
          effort: 'high',
          subagent: false,
          n: 12,
          retried: 2,
          ttft: hist([500, 550, 600, 620, 650, 680, 700, 750, 800, 900, 1000, 1200]),
          firstVisible: hist([
            1500, 1600, 1700, 1800, 1900, 2000, 2100, 2200, 2300, 2500, 2800, 3100,
          ]),
          total: hist([3000, 3200, 3400, 3600, 3800, 4000, 4200, 4400, 4600, 5000, 5500, 6200]),
          decodeTps: hist([500, 520, 540, 550, 560, 580, 600, 620, 640, 660, 680, 700]),
        },
        {
          host: 'mac',
          provider: 'anthropic',
          providerName: 'Anthropic',
          route: 'direct',
          model: 'claude-opus-4-6',
          effort: 'high',
          subagent: false,
          n: 10,
          retried: 0,
          ttft: hist([350, 380, 400, 420, 440, 460, 480, 520, 580, 640]),
          firstVisible: hist([1100, 1200, 1300, 1350, 1400, 1450, 1500, 1600, 1750, 1900]),
          total: hist([2400, 2600, 2800, 3000, 3200, 3400, 3600, 3800, 4100, 4500]),
          decodeTps: hist([550, 570, 590, 600, 610, 620, 640, 650, 670, 690]),
        },
        {
          host: 'vm',
          provider: 'openai',
          providerName: 'OpenAI',
          route: 'direct',
          model: 'gpt-5.4',
          effort: 'low',
          subagent: true,
          n: 5,
          retried: 0,
          ttft: hist([200, 220, 250, 280, 310]),
          firstVisible: hist([250, 270, 300, 330, 360]),
          total: hist([1000, 1100, 1200, 1300, 1500]),
          decodeTps: hist([900, 920, 950, 980, 1020]),
        },
      ],
      buckets: [
        { bucket: prevBucket, cell: 0, ttft: hist([550, 650, 900], 1.05) },
        { bucket: lastBucket, cell: 0, ttft: hist([600, 700, 1100], 1.05) },
        { bucket: lastBucket, cell: 1, ttft: hist([400, 450, 580], 1.05) },
        { bucket: lastBucket, cell: 2, ttft: hist([220, 260, 300], 1.05) },
      ],
    };
    return base;
  });

  await render();
  const initialCalls = vi.mocked(workflow).mock.calls.length;
  const section = () => container.querySelector('section[aria-label="Model latency"]')!;
  expect(stat('median-ttft')).not.toBe('–');

  // Auto-disambiguates claude-opus-4-6 across Hosted Gateway vs Anthropic, and flags low-sample gpt-5.4 (n=5).
  const rows = () => [
    ...section().querySelectorAll<HTMLButtonElement>('button.analytics-latency-row'),
  ];
  expect(rows()).toHaveLength(3);
  expect(section().textContent).toContain('Hosted Gateway');
  expect(section().textContent).toContain('Anthropic');
  expect(section().querySelector('[data-low-sample="true"]')).not.toBeNull();
  expect(section().textContent).toContain(
    'Not counted: old-box, which run a build without latency analytics.',
  );
  expect(section().textContent).toContain('2 earlier calls without recorded effort');

  // Client-side Route, Provider, Host, and Metric switches do NOT re-query the daemon!
  await pick('Route', 'Gateway');
  expect(rows()).toHaveLength(1);
  expect(rows()[0].textContent).toContain('claude-opus-4-6');
  await pick('Route', 'All routes');
  expect(rows()).toHaveLength(3);

  await pick('Latency host', 'vm-alex');
  expect(rows()).toHaveLength(1);
  expect(rows()[0].textContent).toContain('gpt-5.4');
  await pick('Latency host', 'All hosts');

  await pick('Latency metric', 'First visible');
  expect(section().textContent).toContain(
    '3 earlier calls did not record first-visible timestamps',
  );
  await pick('Latency metric', 'tok/s');
  // tok/s defaults to descending (fastest tok/s first -> gpt-5.4 at ~95/s first).
  expect(rows()[0].textContent).toContain('gpt-5.4');
  await pick('Latency metric', 'TTFT');
  expect(vi.mocked(workflow).mock.calls.length).toBe(initialCalls);

  // Pinning a row shows its p50-p95 trend band and Unpin button.
  await act(async () => rows()[0].click());
  expect(rows()[0].getAttribute('aria-pressed')).toBe('true');
  expect(section().querySelector('.analytics-latency-unpin')).not.toBeNull();
  await act(async () =>
    section().querySelector<HTMLButtonElement>('.analytics-latency-unpin')!.click(),
  );
  expect(section().querySelector('.analytics-latency-unpin')).toBeNull();

  // Sortable table header toggles aria-sort.
  const nHeader = section().querySelector<HTMLButtonElement>('th[data-column="n"] button')!;
  await act(async () => nHeader.click());
  expect(nHeader.closest('th')!.getAttribute('aria-sort')).toBe('descending');
  const firstTableRow = section().querySelector('tbody tr')!;
  expect(firstTableRow.textContent).toContain('12');
  expect(firstTableRow.textContent).toContain('2↻');

  // Selecting a subagent-only provider (OpenAI), switching to Top-level, then returning to All
  // must clear the unavailable selection instead of silently reactivating OpenAI.
  await pick('Provider', 'OpenAI');
  expect(rows()).toHaveLength(1);
  expect(rows()[0].textContent).toContain('gpt-5.4');
  await pick('Threads', 'Top-level');
  await pick('Threads', 'All');
  expect(radio('Provider', 'All providers').getAttribute('aria-checked')).toBe('true');
  expect(rows()).toHaveLength(3);
});

it('sorts n by displayed metricN, clears unsupported pins on metric switch, and shows history-only trend models', async () => {
  const hist = (values: number[], gamma = 1.02) => {
    const counts = new Map<number, number>();
    let min = Infinity;
    let max = 0;
    let sum = 0;
    for (const v of values) {
      min = Math.min(min, v);
      max = Math.max(max, v);
      sum += v;
      const bin = v === 0 ? 0 : Math.floor(Math.log(v) / Math.log(gamma)) + 1;
      counts.set(bin, (counts.get(bin) ?? 0) + 1);
    }
    return {
      count: values.length,
      min,
      max,
      sum,
      bins: [...counts.entries()].sort((a, b) => a[0] - b[0]) as [number, number][],
    };
  };

  sixHours();
  withHistory();
  const liveFrom = Date.parse(analyticsQuery('6h', 900, Date.now()).from);
  vi.mocked(workflow).mockImplementation(async (_thread, _operation, input) => {
    const query = input as { from: string; to: string; bucket: number };
    const base = seriesFor(query);
    base.first = new Date(liveFrom - 12 * 3_600_000).toISOString();
    base.history = 'h1';
    const last = base.count - 1;
    if (Date.parse(query.from) < liveFrom) {
      base.latency = {
        summaryGamma: 1.02,
        bucketGamma: 1.05,
        summary: [
          {
            host: 'mac',
            provider: 'openai',
            providerName: 'OpenAI',
            route: 'direct',
            model: 'yesterday-model',
            effort: 'high',
            subagent: false,
            n: 50,
            ttft: hist([300, 350, 400]),
            firstVisible: hist([450, 500, 550]),
            total: hist([1200, 1400, 1600]),
          },
        ],
        buckets: [
          {
            bucket: 1,
            cell: 0,
            ttft: hist([320, 360, 410], 1.05),
            firstVisible: hist([460, 500, 540], 1.05),
          },
          {
            bucket: last,
            cell: 0,
            ttft: hist([330, 370, 420], 1.05),
            firstVisible: hist([470, 510, 550], 1.05),
          },
        ],
      };
      return base;
    }
    base.latency = {
      summaryGamma: 1.02,
      bucketGamma: 1.05,
      summary: [
        {
          host: 'mac',
          provider: 'anthropic',
          providerName: 'Anthropic',
          route: 'direct',
          model: 'legacy-heavy',
          effort: 'high',
          subagent: false,
          n: 100,
          ttft: hist([200, 210, 220]),
        },
        {
          host: 'mac',
          provider: 'anthropic',
          providerName: 'Anthropic',
          route: 'direct',
          model: 'legacy-one-vis',
          effort: 'medium',
          subagent: false,
          n: 80,
          ttft: hist([300, 310, 320]),
          firstVisible: hist([900]),
        },
        {
          host: 'mac',
          provider: 'anthropic',
          providerName: 'Anthropic',
          route: 'direct',
          model: 'modern-ten',
          effort: 'low',
          subagent: false,
          n: 10,
          ttft: hist([400, 410, 420]),
          firstVisible: hist([500, 510, 520, 530, 540, 550, 560, 570, 580, 590]),
        },
      ],
      buckets: [
        { bucket: last, cell: 0, ttft: hist([210], 1.05) },
        { bucket: last, cell: 1, ttft: hist([310], 1.05), firstVisible: hist([900], 1.05) },
        {
          bucket: last,
          cell: 2,
          ttft: hist([410], 1.05),
          firstVisible: hist([540, 550, 560], 1.05),
        },
      ],
    };
    return base;
  });

  await render();
  const section = () => container.querySelector('section[aria-label="Model latency"]')!;
  const barRow = (model: string) =>
    [...section().querySelectorAll<HTMLButtonElement>('button.analytics-latency-row')].find((el) =>
      el.textContent?.includes(model),
    )!;

  // Pin legacy-heavy (0 First visible samples) under TTFT, then switch to First visible.
  await act(async () => barRow('legacy-heavy').click());
  expect(section().querySelector('.analytics-latency-unpin')).not.toBeNull();
  await pick('Latency metric', 'First visible');
  expect(section().querySelector('.analytics-latency-unpin')).toBeNull();
  expect(section().querySelector('.analytics-latency-trend')).not.toBeNull();

  // Sorting n descending under First visible puts modern-ten (10) before legacy-one-vis (1).
  const nHeader = section().querySelector<HTMLButtonElement>('th[data-column="n"] button')!;
  await act(async () => nHeader.click());
  const counts = [...section().querySelectorAll('tbody tr td:nth-child(3)')].map((td) =>
    td.textContent!.trim(),
  );
  expect(counts).toEqual(['10', '1', '0']);

  // Scrolling back loads the earlier page and surfaces yesterday-model in the trend legend.
  await pick('Latency metric', 'TTFT');
  await scrollCharts(100);
  expect(section().querySelector('ul[aria-label="Latency trend series"]')!.textContent).toContain(
    'yesterday-model',
  );
});
