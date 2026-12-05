import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { workflow } from './api';
import { report } from './report';
import { useHosts } from './hosts';
import { rowsStore } from './rows';
import { ThreadReference } from './ThreadReference';
import { LatencySection } from './LatencySection';
import {
  formatDurationMs,
  LATENCY_METRICS,
  overallMedianTtft,
  type LatencyMetric,
} from './analyticsLatency';
import { warpAccent } from './warpStyle';
import {
  analyticsQuery,
  bucketStart,
  BUCKETS,
  bucketFits,
  formatHours,
  formatTokens,
  groupSearches,
  groupTokens,
  evict,
  inFlightOf,
  type Layer,
  mergeRead,
  nextEdge,
  niceMax,
  NO_WARP_COLOR,
  MAX_BUCKETS,
  type Page,
  pageBuckets,
  type Part,
  partMax,
  peaksOf,
  rangeQuery,
  retryAfter,
  toLive,
  TOKEN_KINDS,
  type Track,
  track,
  withEarlier,
  type BucketSeconds,
  type Scope,
  searchesTodayOf,
  searchThreadsOf,
  todayOf,
  tokenLayers,
  type TokenView,
  warpLayers,
  WINDOWS,
  type WindowId,
} from './analyticsSeries';
import type { AnalyticsSeries, Thread, Warp } from './types';

const VIEW_KEY = 'river-pilot-analytics-view';
/** Fewest milliseconds between two refreshes that live activity triggers. */
const REFRESH_MS = 2_000;
const CHART_HEIGHT = 132;
const MIN_BAR = 5;
const AXIS_WIDTH = 36;
/** The strip left of a chart's oldest bucket while earlier ones exist. */
const EARLIER_WIDTH = 72;

interface View {
  window: WindowId;
  bucket: BucketSeconds;
  scope: Scope;
  tokens: TokenView;
  /** Add every linked host's series to this host's. */
  hosts: 'this' | 'all';
  /** Active latency chart/table metric. */
  latencyMetric: LatencyMetric;
}

const DEFAULT_VIEW: View = {
  window: '24h',
  bucket: 900,
  scope: 'all',
  tokens: 'type',
  hosts: 'all',
  latencyMetric: 'ttft',
};

function savedView(): View {
  try {
    const saved = JSON.parse(localStorage.getItem(VIEW_KEY) ?? '{}') as Partial<View>;
    const view: View = {
      ...DEFAULT_VIEW,
      ...saved,
      latencyMetric: LATENCY_METRICS.some((entry) => entry.id === saved.latencyMetric)
        ? saved.latencyMetric!
        : DEFAULT_VIEW.latencyMetric,
    };
    const valid =
      WINDOWS.some((entry) => entry.id === view.window) &&
      BUCKETS.some((entry) => entry.seconds === view.bucket) &&
      ['all', 'top', 'sub'].includes(view.scope) &&
      ['type', 'warp'].includes(view.tokens) &&
      ['this', 'all'].includes(view.hosts) &&
      bucketFits(view.window, view.bucket);
    return valid ? view : DEFAULT_VIEW;
  } catch {
    return DEFAULT_VIEW;
  }
}

/** The last answer per window and bucket, so a reopened page shows it while it refreshes. */
const cached = new Map<string, AnalyticsSeries>();

/** Each answer's chart layers, per chart and view, kept as long as the answer is. */
const layersCache = new WeakMap<AnalyticsSeries, Map<string, Omit<Part, 'start' | 'count'>>>();

/** A time range the charts show, from one bucket's start to another's. */
interface Visible {
  from: number;
  to: number;
}

/** How the charts scroll together, and how far back they reach. */
interface Scroll {
  /** What the charts show while scrolled back; none while they follow the newest buckets. */
  visible?: Visible;
  /** Whether buckets before the first exist, and whether the first page is being read. */
  earlier?: 'more' | 'loading';
  onVisible(visible: Visible | undefined): void;
  /** Adds a chart's scroller to the charts that scroll together; returns its removal. */
  join(scroller: HTMLDivElement): () => void;
  /** Scrolls the other charts to where `scroller` is. */
  follow(scroller: HTMLDivElement): void;
  /** Notes where the charts are scrolled back to: the bucket at their left edge, and how far into it. */
  place(bucket: number, into: number): void;
  /** Where the charts were last scrolled back to. */
  placed(): { bucket: number; into: number };
}

/** Where the page last scrolled each chart itself. */
const scrolledTo = new WeakMap<HTMLElement, number>();

/** Scrolls `scroller` to `left`, and notes where that put it. */
function scrollTo(scroller: HTMLElement, left: number) {
  scroller.scrollLeft = left;
  scrolledTo.set(scroller, scroller.scrollLeft);
}

/**
 * Whether a scroll event on `scroller` only reports where the page itself
 * last put it. WebKit can deliver one a frame late, after the reader has
 * scrolled another chart, so acting on it would undo that scroll.
 */
function echoes(scroller: HTMLElement) {
  const left = scrolledTo.get(scroller);
  if (left !== undefined && Math.abs(scroller.scrollLeft - left) < 1) return true;
  scrolledTo.delete(scroller);
  return false;
}

function Segmented<T extends string | number>({
  label,
  value,
  options,
  change,
}: {
  label: string;
  value: T;
  options: { value: T; label: string; disabled?: boolean; title?: string }[];
  change(value: T): void;
}) {
  return (
    <div className="segmented" role="radiogroup" aria-label={label}>
      {options.map((option) => (
        <button
          key={String(option.value)}
          type="button"
          role="radio"
          aria-checked={value === option.value}
          className={value === option.value ? 'active' : ''}
          disabled={option.disabled}
          title={option.title}
          onClick={() => {
            change(option.value);
          }}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

export function Analytics({
  warps,
  threads = [],
  active,
  openThread,
}: {
  warps: Warp[];
  /** Threads this window knows, for live titles and links. */
  threads?: readonly Thread[];
  active: boolean;
  openThread?(id: string): void;
}) {
  const [view, setView] = useState(savedView);
  const hosts = useHosts().hosts;
  const linked = hosts.length > 0;
  const allHosts = linked && view.hosts === 'all';
  // A host connecting or dropping changes what All hosts adds up.
  const linkStates = allHosts ? hosts.map((host) => `${host.name}:${host.state}`).join() : '';
  const key = `${view.window}:${view.bucket}:${allHosts ? 'all' : 'this'}`;
  const [series, setSeries] = useState<AnalyticsSeries | undefined>(() => cached.get(key));
  /** The pages before the live window the reader scrolled back over. */
  const [pages, setPages] = useState<Page[]>([]);
  const [visible, setVisible] = useState<Visible>();
  /** Bumped when a page read ends, or a failed one may be read again. */
  const [retry, setRetry] = useState(0);
  const keyRef = useRef(key);
  /** The page being read, one at a time. */
  const reading = useRef<string>(undefined);
  const scrollers = useRef(new Set<HTMLDivElement>());
  const [failed, setFailed] = useState(false);
  const change = (patch: Partial<View>) =>
    setView((current) => {
      const next = { ...current, ...patch };
      if (!bucketFits(next.window, next.bucket))
        next.bucket = BUCKETS.find((entry) => bucketFits(next.window, entry.seconds))!.seconds;
      localStorage.setItem(VIEW_KEY, JSON.stringify(next));
      return next;
    });
  const [shownKey, setShownKey] = useState(key);
  // A new window or bucket keeps showing the last series until its own
  // arrives, and starts again from its newest buckets.
  if (shownKey !== key) {
    setShownKey(key);
    if (cached.has(key)) setSeries(cached.get(key));
    setPages([]);
    setVisible(undefined);
  }
  const stale = !!series && !cached.has(key);
  useEffect(() => {
    keyRef.current = key;
  }, [key]);

  useEffect(() => {
    if (!active) return;
    let stopped = false;
    let loading = false;
    let pending = false;
    let last = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let edge: ReturnType<typeof setTimeout> | undefined;
    const load = async () => {
      if (loading) {
        pending = true;
        return;
      }
      loading = true;
      last = Date.now();
      try {
        const now = Date.now();
        const next = await workflow<AnalyticsSeries>('', 'analytics', {
          ...analyticsQuery(view.window, view.bucket, now),
          hosts: allHosts,
          latency: true,
        });
        if (stopped) return;
        cached.set(key, next);
        setSeries(next);
        setFailed(false);
      } catch (error) {
        if (stopped) return;
        setFailed(true);
        void report(error);
      } finally {
        loading = false;
        // The window rolls at the next bucket edge, after a failed read too.
        clearTimeout(edge);
        if (!stopped)
          edge = setTimeout(schedule, nextEdge(view.bucket, Date.now()) - Date.now() + 500);
        if (pending && !stopped) {
          pending = false;
          schedule();
        }
      }
    };
    const schedule = () => {
      if (timer !== undefined || stopped) return;
      timer = setTimeout(
        () => {
          timer = undefined;
          void load();
        },
        Math.max(0, last + REFRESH_MS - Date.now()),
      );
    };
    // A request leaving (`context`), a call finishing (a measured `usage`),
    // or a thread's status or warp changing moves the series.
    const stop = rowsStore.onChanges((changes) => {
      if (
        changes.everything ||
        changes.touched.has('threads') ||
        changes.events.some(
          ({ body }) =>
            body.kind === 'context' || (body.kind === 'usage' && body.estimated === false),
        )
      )
        schedule();
    });
    void load();
    return () => {
      stopped = true;
      stop();
      clearTimeout(timer);
      clearTimeout(edge);
    };
  }, [active, key, view.window, view.bucket, allHosts, linkStates]);

  // The pages follow the view: they reach the live window as it rolls on,
  // gain the page before the oldest once the view comes within a view of
  // it, back to the first request, and let go of the data of any more than
  // three views from it.
  let arranged = pages;
  if (series) {
    const liveFrom = Date.parse(series.from);
    arranged = toLive(arranged, view.bucket, liveFrom, pageBuckets(view.window, view.bucket));
    const shownRange = visible ?? { from: liveFrom, to: Date.parse(series.to) };
    const span = Math.max(1, shownRange.to - shownRange.from);
    const oldest = arranged[0]?.from ?? liveFrom;
    if (
      visible &&
      series.first &&
      Date.parse(series.first) < oldest &&
      visible.from - span < oldest
    )
      arranged = withEarlier(arranged, view.window, view.bucket, oldest);
    arranged = evict(arranged, shownRange.from - 3 * span, shownRange.to + 3 * span);
  }
  if (arranged !== pages) setPages(arranged);

  // Reads the unread or outdated page nearest the view within a view of
  // it, one at a time; a page whose read failed waits longer each time.
  useEffect(() => {
    if (!active || !series || !visible || reading.current) return;
    const token = series.history;
    const span = Math.max(1, visible.to - visible.from);
    const middle = (visible.from + visible.to) / 2;
    const now = Date.now();
    const near = pages.filter(
      (page) =>
        (!page.series || page.token !== token) &&
        page.to > visible.from - span &&
        page.from < visible.to + span,
    );
    const due = (page: Page) =>
      !page.failed || now >= page.failed.at + retryAfter(page.failed.times);
    let timer: ReturnType<typeof setTimeout> | undefined;
    const waiting = near.filter((page) => !due(page));
    if (waiting.length)
      timer = setTimeout(
        () => setRetry((count) => count + 1),
        Math.max(
          0,
          Math.min(...waiting.map((page) => page.failed!.at + retryAfter(page.failed!.times))) -
            now,
        ),
      );
    const page = near
      .filter(due)
      .sort(
        (a, b) => Math.abs((a.from + a.to) / 2 - middle) - Math.abs((b.from + b.to) / 2 - middle),
      )[0];
    if (page) {
      const id = `${key}:${page.from}:${page.to}`;
      const same = (entry: Page) => entry.from === page.from && entry.to === page.to;
      // Pages the live window rolled past join into pages of up to two
      // windows, which one read still holds.
      const limit = Math.min(MAX_BUCKETS, 2 * pageBuckets(view.window, view.bucket));
      reading.current = id;
      workflow<AnalyticsSeries>('', 'analytics', {
        ...rangeQuery(view.bucket, page.from, page.to, now),
        hosts: allHosts,
        latency: true,
      })
        .then(
          (read) => {
            if (keyRef.current !== key) return;
            // A page read under other history than the live window's (a
            // host missing from it, history changing meanwhile) shows, and
            // is read again after a wait.
            const differs = read.history !== token;
            setPages((current) =>
              mergeRead(
                current.map((entry) =>
                  same(entry)
                    ? {
                        from: entry.from,
                        to: entry.to,
                        count: entry.count,
                        series: read,
                        token: read.history,
                        failed: differs
                          ? { times: (entry.failed?.times ?? 0) + 1, at: Date.now() }
                          : undefined,
                      }
                    : entry,
                ),
                limit,
              ),
            );
          },
          (error: unknown) => {
            void report(error);
            if (keyRef.current !== key) return;
            setPages((current) =>
              current.map((entry) =>
                same(entry)
                  ? { ...entry, failed: { times: (entry.failed?.times ?? 0) + 1, at: Date.now() } }
                  : entry,
              ),
            );
          },
        )
        .finally(() => {
          if (reading.current === id) reading.current = undefined;
          setRetry((count) => count + 1);
        });
    }
    return () => clearTimeout(timer);
  }, [active, series, visible, pages, key, retry, allHosts, view.bucket, view.window]);

  const onVisible = useCallback(
    (next: Visible | undefined) =>
      setVisible((current) =>
        current?.from === next?.from && current?.to === next?.to ? current : next,
      ),
    [],
  );
  const oldest = arranged[0]?.from ?? (series ? Date.parse(series.from) : 0);
  const earlier =
    series?.first && Date.parse(series.first) < oldest
      ? arranged[0] && !arranged[0].series
        ? ('loading' as const)
        : ('more' as const)
      : undefined;
  // The charts scroll together: one view of the same buckets.
  const join = useCallback((scroller: HTMLDivElement) => {
    const others = scrollers.current;
    // A chart that appears joins the others where they are.
    const other = [...others][0];
    if (other) scrollTo(scroller, other.scrollLeft);
    others.add(scroller);
    return () => {
      others.delete(scroller);
    };
  }, []);
  const follow = useCallback((scroller: HTMLDivElement) => {
    for (const other of scrollers.current)
      if (other !== scroller && other.scrollLeft !== scroller.scrollLeft)
        scrollTo(other, scroller.scrollLeft);
  }, []);
  // Where the charts are, by the start of the bucket at their left edge,
  // which earlier pages arriving do not move.
  const anchor = useRef({ bucket: 0, into: 0 });
  const place = useCallback((bucket: number, into: number) => {
    anchor.current = { bucket, into };
  }, []);
  const placed = useCallback(() => anchor.current, []);
  const scroll = useMemo(
    () => ({ visible, earlier, onVisible, join, follow, place, placed }),
    [visible, earlier, onVisible, join, follow, place, placed],
  );
  const latencyScroll = useMemo(() => ({ ...scroll, scrollTo, echoes }), [scroll]);

  // Each chart's layers over every page and the live window. A page's are
  // worked out once, when it is read: a refresh redoes only the live
  // window's.
  const tracks = useMemo(() => {
    if (!series) return undefined;
    const colorOf = (warp: Warp) => warpAccent(warp);
    const signature = `${view.scope}:${view.tokens}:${warps
      .map((warp) => `${warp.id}/${warp.name}/${warp.color}`)
      .join()}`;
    const layersOf = (
      answer: AnalyticsSeries,
      chart: string,
      compute: (answer: AnalyticsSeries) => { layers: Layer[]; line?: number[] },
    ) => {
      let charts = layersCache.get(answer);
      if (!charts) layersCache.set(answer, (charts = new Map()));
      const id = `${chart}:${signature}`;
      let part = charts.get(id);
      if (!part) {
        const { layers, line } = compute(answer);
        part = { layers, line, max: partMax(layers, line) };
        charts.set(id, part);
      }
      return part;
    };
    const from = arranged[0]?.from ?? Date.parse(series.from);
    const chart = (
      name: string,
      order: string[],
      compute: (answer: AnalyticsSeries) => { layers: Layer[]; line?: number[] },
    ): Track => {
      const parts: Part[] = [];
      let start = 0;
      for (const page of arranged) {
        parts.push({
          start,
          count: page.count,
          ...(page.series && layersOf(page.series, name, compute)),
        });
        start += page.count;
      }
      parts.push({ start, count: series.count, ...layersOf(series, name, compute) });
      return track(from, series.bucket, series.count, parts, order);
    };
    const warpOrder = [...warps.map((warp) => warp.id), 'none'];
    return {
      sampling: chart('sampling', warpOrder, (answer) => ({
        layers: warpLayers(answer, warps, view.scope, (group) => group.sampling, colorOf),
        line: peaksOf(answer, view.scope),
      })),
      tokens: chart(
        'tokens',
        view.tokens === 'type' ? TOKEN_KINDS.map((entry) => entry.kind) : warpOrder,
        (answer) => ({
          layers:
            view.tokens === 'type'
              ? tokenLayers(answer, view.scope)
              : warpLayers(answer, warps, view.scope, groupTokens, colorOf),
        }),
      ),
      searches: chart('searches', warpOrder, (answer) => ({
        layers: warpLayers(answer, warps, view.scope, groupSearches, colorOf),
      })),
    };
  }, [arranged, series, warps, view.scope, view.tokens]);
  const peaks = series ? peaksOf(series, view.scope) : [];
  const today = series ? todayOf(series, view.scope) : undefined;
  const searchesToday = series ? searchesTodayOf(series, view.scope) : undefined;
  const medianTtft = useMemo(() => overallMedianTtft(series, view.scope), [series, view.scope]);
  return (
    <div className="analytics document-body" aria-label="Analytics" aria-busy={stale}>
      <div className="analytics-controls">
        <Segmented
          label="Window"
          value={view.window}
          options={WINDOWS.map((entry) => ({ value: entry.id, label: entry.label }))}
          change={(window) => change({ window })}
        />
        <Segmented
          label="Bucket"
          value={view.bucket}
          options={BUCKETS.map((entry) => ({
            value: entry.seconds,
            label: entry.label,
            disabled: !bucketFits(view.window, entry.seconds),
            title: !bucketFits(view.window, entry.seconds)
              ? `Too many or too few ${entry.label} buckets for ${view.window}`
              : undefined,
          }))}
          change={(bucket) => change({ bucket })}
        />
        <Segmented
          label="Threads"
          value={view.scope}
          options={[
            { value: 'all', label: 'All' },
            { value: 'top', label: 'Top-level' },
            { value: 'sub', label: 'Subagents' },
          ]}
          change={(scope) => change({ scope })}
        />
        {linked && (
          <Segmented
            label="Hosts"
            value={view.hosts}
            options={[
              { value: 'this', label: 'This host' },
              { value: 'all', label: 'All hosts' },
            ]}
            change={(hosts) => change({ hosts })}
          />
        )}
      </div>
      <div className="analytics-stats" role="group" aria-label="Analytics summary">
        <Stat
          id="peak"
          label={`Peak in ${view.window}`}
          value={series ? String(Math.max(0, ...peaks)) : '–'}
        />
        <Stat
          id="now"
          label="Sampling now"
          value={series ? String(inFlightOf(series, view.scope)) : '–'}
        />
        <Stat
          id="tokens-today"
          label="Tokens today"
          value={today ? formatTokens(today.tokens) : '–'}
        />
        <Stat
          id="hours-today"
          label="Agent-hours today"
          value={today ? formatHours(today.seconds) : '–'}
        />
        <Stat
          id="searches-today"
          label="Searches today"
          value={searchesToday === undefined ? '–' : searchesToday.toLocaleString()}
        />
        <Stat
          id="median-ttft"
          label={`Median TTFT (${view.window})`}
          value={formatDurationMs(medianTtft)}
        />
      </div>
      {failed && !series && <p className="muted analytics-empty">Couldn't load analytics.</p>}
      {series && tracks && (
        <>
          <section className="analytics-chart" aria-label="Parallel sampling threads">
            <h3>
              Parallel sampling threads
              <span className="muted">
                {series.peaksSummed
                  ? " · average per bucket, peak line adds each host's peak"
                  : ' · average per bucket, peak line'}
              </span>
            </h3>
            <Chart
              key={key}
              track={tracks.sampling}
              scroll={scroll}
              line
              format={(value) => (Number.isInteger(value) ? String(value) : value.toFixed(1))}
              unit="threads"
              legend="Warps"
            />
          </section>
          <section className="analytics-chart" aria-label="Tokens">
            <h3>
              Tokens
              <Segmented
                label="Token view"
                value={view.tokens}
                options={[
                  { value: 'type', label: 'By type' },
                  { value: 'warp', label: 'By warp' },
                ]}
                change={(tokens) => change({ tokens })}
              />
            </h3>
            <Chart
              key={key}
              track={tracks.tokens}
              scroll={scroll}
              format={formatTokens}
              unit="tokens"
              legend={view.tokens === 'type' ? 'Token types' : 'Warps'}
            />
          </section>
          <LatencySection
            series={series}
            pages={arranged}
            chartKey={key}
            scroll={latencyScroll}
            scope={view.scope}
            window={view.window}
            metric={view.latencyMetric}
            onMetric={(latencyMetric) => change({ latencyMetric })}
          />
          {series.webSearch && (
            <WebSearches
              series={series}
              chartKey={key}
              track={tracks.searches}
              scroll={scroll}
              scope={view.scope}
              window={view.window}
              warps={warps}
              threads={threads}
              openThread={openThread}
            />
          )}
          <p className="muted analytics-note">
            {series.hosts?.length ? (
              <>
                {'Hosts: '}
                {series.hosts.map((host, index) => (
                  <span
                    key={host.host}
                    data-host={host.host}
                    title={host.included ? undefined : `Not included: ${host.reason ?? ''}`}
                  >
                    {index > 0 && ', '}
                    {host.name}
                    {!host.included && ' (not included)'}
                  </span>
                ))}
                {'. '}
              </>
            ) : (
              "This host's threads. "
            )}
            A thread samples from its model request to the call's completion.
          </p>
        </>
      )}
    </div>
  );
}

const countFormat = (value: number) =>
  Number.isInteger(value) ? value.toLocaleString() : value.toFixed(1);

/** Searches over the window by warp, and the threads that searched most. */
function WebSearches({
  series,
  chartKey,
  track,
  scroll,
  scope,
  window,
  warps,
  threads,
  openThread,
}: {
  series: AnalyticsSeries;
  chartKey: string;
  track: Track;
  scroll: Scroll;
  scope: Scope;
  window: WindowId;
  warps: Warp[];
  threads: readonly Thread[];
  openThread?(id: string): void;
}) {
  const rows = searchThreadsOf(series, scope);
  const missing = series.webSearch?.missing ?? [];
  const quota = series.webSearch?.quota;
  return (
    <section className="analytics-chart analytics-searches" aria-label="Web searches">
      <h3>
        Web searches
        {quota && quota.limit > 0 && (
          <span className="muted" data-quota>
            {`· ${quota.used.toLocaleString()} of ${quota.limit.toLocaleString()} Serper daily limit used`}
          </span>
        )}
      </h3>
      {track.layers.length ? (
        <Chart
          key={chartKey}
          track={track}
          scroll={scroll}
          format={countFormat}
          unit="searches"
          legend="Warps"
        />
      ) : (
        <p className="muted analytics-empty">No web searches in {window}.</p>
      )}
      {rows.length > 0 && (
        <table className="analytics-table" aria-label="Web searches by thread">
          <thead>
            <tr>
              <th scope="col">Thread</th>
              <th scope="col">Searches</th>
              <th scope="col">Last searched</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => {
              const thread = threads.find((entry) => entry.id === row.thread);
              const warp = warps.find((entry) => entry.id === row.warp);
              return (
                <tr key={row.thread} data-thread={row.thread}>
                  <td>
                    <span
                      className="analytics-swatch"
                      data-warp={warp?.id ?? 'none'}
                      title={warp?.name ?? 'No warp'}
                      style={{ background: warp ? warpAccent(warp) : NO_WARP_COLOR }}
                    />
                    <ThreadReference
                      id={row.thread}
                      label={thread?.title || row.title || 'Unknown thread'}
                      open={thread ? openThread : undefined}
                    />
                  </td>
                  <td>{row.count.toLocaleString()}</td>
                  <td>
                    <time dateTime={row.last}>
                      {new Date(row.last).toLocaleString(undefined, {
                        month: 'short',
                        day: 'numeric',
                        hour: 'numeric',
                        minute: '2-digit',
                      })}
                    </time>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
      {missing.length > 0 && (
        <p className="muted analytics-note">
          Not counted: {missing.join(', ')}, which run a build without web search analytics.
        </p>
      )}
    </section>
  );
}

function Stat({ id, label, value }: { id: string; label: string; value: string }) {
  return (
    <div className="analytics-stat" data-stat={id}>
      <strong>{value}</strong>
      <span>{label}</span>
    </div>
  );
}

function tickEvery(bucket: number, width: number) {
  const steps = [1, 2, 3, 4, 6, 12, 24, 48, 96, 168, 336].map((hours) => (hours * 3_600) / bucket);
  return steps.find((step) => step >= 1 && Number.isInteger(step) && step * width >= 64) ?? 1;
}

function tickLabel(at: number, bucket: number) {
  const date = new Date(at);
  if (bucket >= 86_400 || (date.getHours() === 0 && date.getMinutes() === 0))
    return date.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
  return date.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' });
}

/** The index of the bucket starting at `at`; day buckets last 23 to 25 hours. */
function bucketIndex(from: number, bucket: number, at: number) {
  return Math.round((at - from) / (bucket * 1_000));
}

function Chart({
  track,
  scroll,
  line,
  format,
  unit,
  legend,
}: {
  track: Track;
  scroll: Scroll;
  /** Draw each bucket's peak, the layers' line, over the bars. */
  line?: boolean;
  format(value: number): string;
  unit: string;
  /** What the chart's layers are, as its legend's label. */
  legend: string;
}) {
  const scroller = useRef<HTMLDivElement>(null);
  /** Where the buckets started, how wide they and the view were, at the last layout. */
  const placed = useRef<{
    from: number;
    bucket: number;
    zone: number;
    bar: number;
    page: number;
  }>(undefined);
  const [width, setWidth] = useState(0);
  const [hovered, setHover] = useState<number>();
  // A bucket hovered in a longer window is gone once a shorter one arrives.
  const hover = hovered !== undefined && hovered < track.count ? hovered : undefined;
  const { join } = scroll;
  useLayoutEffect(() => {
    const element = scroller.current;
    if (!element) return;
    const observer = new ResizeObserver(() => setWidth(element.clientWidth));
    observer.observe(element);
    setWidth(element.clientWidth);
    const leave = join(element);
    return () => {
      observer.disconnect();
      leave();
    };
  }, [join]);
  // The live window fills the chart; earlier buckets keep its scale.
  const bar = Math.max(MIN_BAR, width / Math.max(1, track.live));
  const total = Math.round(bar * track.count);
  const zone = scroll.earlier ? EARLIER_WIDTH : 0;
  const pinned = scroll.visible === undefined;
  const size = track.bucket * 1_000;
  const startOf = (index: number) => bucketStart(track.from, track.bucket, index);
  /** Where the chart last scrolled itself to its newest buckets. */
  const pinnedAt = useRef<number>(undefined);
  /** Buckets in one view. */
  const page = Math.max(1, Math.ceil(width / bar));
  /** Where the reader is scrolled back to, in buckets from the first. */
  const anchored = () => {
    const { bucket, into } = scroll.placed();
    return bucketIndex(track.from, track.bucket, bucket) + into;
  };
  /** The range the charts show from `position` buckets in, by whole views. */
  const rangeAt = (position: number) => {
    const block = Math.floor(Math.max(0, position) / page) * page;
    return {
      from: startOf(Math.min(block, Math.max(0, track.count - 1))),
      to: startOf(Math.min(track.count, block + 2 * page)),
    };
  };
  // The chart opens on its newest buckets and follows them while the
  // reader has not scrolled back. Scrolled back, it keeps the buckets in
  // view in place as earlier ones arrive or the chart is resized, and says
  // what it shows when its view holds more or fewer buckets.
  useLayoutEffect(() => {
    const element = scroller.current;
    const before = placed.current;
    placed.current = { from: track.from, bucket: track.bucket, zone, bar, page };
    if (!element) return;
    if (pinned) {
      // A chart at its end, wherever the browser put it as its buckets
      // changed, already shows the newest. Elsewhere, it moves there only
      // from where it last put itself: a scroll the reader made since,
      // whose event is still to come, wins however many renders come first.
      if (element.scrollLeft >= element.scrollWidth - element.clientWidth - 1)
        pinnedAt.current = element.scrollLeft;
      else if (
        pinnedAt.current === undefined ||
        Math.abs(element.scrollLeft - pinnedAt.current) < 1
      ) {
        scrollTo(element, element.scrollWidth);
        pinnedAt.current = element.scrollLeft;
      }
      return;
    }
    pinnedAt.current = undefined;
    if (before?.bucket !== track.bucket) return;
    if (before.from !== track.from || before.zone !== zone || before.bar !== bar)
      scrollTo(element, zone + anchored() * bar);
    if (before.page !== page) scroll.onVisible(rangeAt(anchored()));
  });
  // Only the buckets within a view either side of the reader's are drawn,
  // so a chart scrolled back months draws no more than a fresh one.
  const at = Math.floor(Math.max(0, pinned ? track.count - page : anchored()));
  const first = Math.max(0, at - page);
  const last = Math.min(track.count, at + 2 * page);
  const partAt = (index: number) => {
    let [low, high] = [0, track.parts.length - 1];
    while (low < high) {
      const middle = (low + high + 1) >> 1;
      if (track.parts[middle].start <= index) low = middle;
      else high = middle - 1;
    }
    return track.parts[low];
  };
  const drawn = track.parts
    .filter((part) => part.start < last && part.start + part.count > first)
    .map((part) => ({
      part,
      values: new Map(part.layers?.map((layer) => [layer.key, layer.values])),
      indices: Array.from(
        { length: Math.min(last, part.start + part.count) - Math.max(first, part.start) },
        (_, offset) => Math.max(first, part.start) + offset,
      ),
    }));
  const valueAt = (index: number, key: string) => {
    const part = partAt(index);
    return part.layers?.find((layer) => layer.key === key)?.values[index - part.start] ?? 0;
  };
  const max = niceMax(track.max);
  const y = (value: number) => CHART_HEIGHT - (value / max) * CHART_HEIGHT;
  const every = tickEvery(track.bucket, bar);
  const local = (at: number) => at - new Date(at).getTimezoneOffset() * 60_000;
  // Ticks fall every `every` buckets, on a round local time when one lines
  // up (a zone with a fractional offset may have none) and from the first
  // bucket otherwise.
  const firstTick =
    track.bucket === 86_400
      ? 0
      : Math.max(
          0,
          Array.from({ length: Math.min(every, track.count) }, (_, index) => index).findIndex(
            (index) => local(startOf(index)) % (every * size) === 0,
          ),
        );
  const ticks = Array.from({ length: last - first }, (_, offset) => first + offset).filter(
    (index) => index >= firstTick && (index - firstTick) % every === 0,
  );
  const path = line
    ? drawn
        .filter(({ part }) => part.line)
        .map(({ part, indices }) =>
          indices
            .map(
              (index, position) =>
                `${position === 0 ? 'M' : 'L'}${(index * bar).toFixed(1)},${y(part.line![index - part.start]).toFixed(1)}H${((index + 1) * bar).toFixed(1)}`,
            )
            .join(''),
        )
        .join('')
    : '';
  const hoverPart = hover === undefined ? undefined : partAt(hover);
  const hoverValues =
    hover === undefined || !hoverPart?.layers
      ? []
      : track.layers
          .map((layer) => ({ layer, value: valueAt(hover, layer.key) }))
          .filter(({ value }) => value > 0);
  const hoverLine =
    hover !== undefined && hoverPart?.line ? hoverPart.line[hover - hoverPart.start] : undefined;
  return (
    <>
      <div className="analytics-plot">
        <div className="analytics-axis" style={{ width: AXIS_WIDTH, height: CHART_HEIGHT }}>
          <span style={{ top: 0 }}>{format(max)}</span>
          <span style={{ top: CHART_HEIGHT / 2 }}>{format(max / 2)}</span>
          <span style={{ top: CHART_HEIGHT }}>0</span>
        </div>
        <div
          ref={scroller}
          className="analytics-scroll"
          onMouseLeave={() => setHover(undefined)}
          onScroll={(event) => {
            const element = event.currentTarget;
            if (echoes(element)) return;
            const end = element.scrollLeft + element.clientWidth >= element.scrollWidth - 2;
            // At the end, the chart follows the newest buckets from here.
            if (end) pinnedAt.current = element.scrollLeft;
            // Following them already, a chart at its end has nothing to
            // tell the others: the browser puts it there itself when its
            // buckets shrink, and moving them could undo a scroll the
            // reader just made in one of them.
            if (end && pinned) return;
            const position = Math.max(0, element.scrollLeft - zone) / bar;
            scroll.place(startOf(Math.floor(position)), position - Math.floor(position));
            scroll.follow(element);
            scroll.onVisible(end ? undefined : rangeAt(position));
          }}
          onMouseMove={(event) => {
            const rect = event.currentTarget.getBoundingClientRect();
            const x = event.clientX - rect.left + event.currentTarget.scrollLeft - zone;
            const index = Math.floor(x / bar);
            setHover(index >= 0 && index < track.count ? index : undefined);
          }}
        >
          <div className="analytics-track">
            {zone > 0 && (
              <div
                className="analytics-earlier muted"
                data-earlier={scroll.earlier}
                style={{ width: zone, height: CHART_HEIGHT }}
              >
                {scroll.earlier === 'loading' ? 'Loading…' : 'Earlier'}
              </div>
            )}
            <svg
              width={total}
              height={CHART_HEIGHT + 16}
              role="img"
              aria-label={`${unit} per ${BUCKETS.find((entry) => entry.seconds === track.bucket)?.label ?? `${track.bucket}s`} bucket`}
            >
              <line
                className="analytics-grid"
                x1={0}
                x2={total}
                y1={CHART_HEIGHT / 2}
                y2={CHART_HEIGHT / 2}
              />
              <line
                className="analytics-baseline"
                x1={0}
                x2={total}
                y1={CHART_HEIGHT}
                y2={CHART_HEIGHT}
              />
              {drawn.map(({ part, values, indices }) =>
                !part.layers ? (
                  <rect
                    key={`unread-${part.start}`}
                    className="analytics-unread"
                    x={indices[0] * bar}
                    y={0}
                    width={indices.length * bar}
                    height={CHART_HEIGHT}
                  />
                ) : (
                  indices.map((index) => {
                    let top = CHART_HEIGHT;
                    const bars = track.layers.flatMap((layer) => {
                      const value = values.get(layer.key)?.[index - part.start] ?? 0;
                      if (value <= 0) return [];
                      const height = (value / max) * CHART_HEIGHT;
                      top -= height;
                      return [
                        <rect
                          key={layer.key}
                          data-layer={layer.key}
                          x={index * bar + (bar > 3 ? 0.5 : 0)}
                          y={top}
                          width={Math.max(1, bar - (bar > 3 ? 1 : 0))}
                          height={height}
                          fill={layer.color}
                        />,
                      ];
                    });
                    return bars.length ? <g key={index}>{bars}</g> : null;
                  })
                ),
              )}
              {path && <path className="analytics-peak" d={path} />}
              {ticks.map((index) => (
                <text
                  key={index}
                  className="analytics-tick"
                  x={index * bar + 2}
                  y={CHART_HEIGHT + 13}
                >
                  {tickLabel(startOf(index), track.bucket)}
                </text>
              ))}
              {hover !== undefined && (
                <rect
                  className="analytics-hover"
                  x={hover * bar}
                  y={0}
                  width={bar}
                  height={CHART_HEIGHT}
                />
              )}
            </svg>
          </div>
        </div>
        {hover !== undefined && (
          <div className="analytics-tooltip" role="tooltip">
            <strong>
              {new Date(startOf(hover)).toLocaleString(undefined, {
                month: 'short',
                day: 'numeric',
                hour: 'numeric',
                minute: '2-digit',
              })}
            </strong>
            {!hoverPart?.layers ? (
              <span className="muted">Loading…</span>
            ) : (
              <>
                {hoverLine !== undefined && <span>Peak {hoverLine}</span>}
                {hoverValues.map(({ layer, value }) => (
                  <span key={layer.key}>
                    <i className="analytics-swatch" style={{ background: layer.color }} />
                    {layer.label} {format(value)}
                  </span>
                ))}
                {!hoverValues.length && !hoverLine && <span className="muted">Nothing</span>}
              </>
            )}
          </div>
        )}
      </div>
      <ul className="analytics-legend" aria-label={legend}>
        {track.layers.map((layer) => (
          <li key={layer.key} data-layer={layer.key}>
            <span className="analytics-swatch" style={{ background: layer.color }} />
            {layer.label}
          </li>
        ))}
        {line && (
          <li data-layer="peak">
            <span className="analytics-swatch analytics-peak-swatch" />
            Peak
          </li>
        )}
      </ul>
    </>
  );
}
