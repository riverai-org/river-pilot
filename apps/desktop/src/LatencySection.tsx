import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  buildLatencyRows,
  buildLatencyTrend,
  formatDecodeTps,
  formatDurationMs,
  formatEffort,
  formatMetricValue,
  formatRoute,
  LATENCY_METRICS,
  latencyFilterOptions,
  LOW_SAMPLE_THRESHOLD,
  sortLatencyRows,
  trendPointAt,
  type LatencyFilters,
  type LatencyMetric,
  type LatencyRouteFilter,
  type LatencyRow,
  type LatencySortColumn,
  type LatencyTrendTrack,
} from './analyticsLatency';
import {
  bucketStart,
  BUCKETS,
  niceMax,
  type Page,
  type Scope,
  type WindowId,
} from './analyticsSeries';
import type { AnalyticsSeries } from './types';

const TREND_HEIGHT = 112;
const AXIS_WIDTH = 36;
const MIN_BAR = 5;
const EARLIER_WIDTH = 72;

export interface LatencyScroll {
  visible?: { from: number; to: number };
  earlier?: 'more' | 'loading';
  onVisible(visible: { from: number; to: number } | undefined): void;
  join(scroller: HTMLDivElement): () => void;
  follow(scroller: HTMLDivElement): void;
  place(bucket: number, into: number): void;
  placed(): { bucket: number; into: number };
  scrollTo(scroller: HTMLElement, left: number): void;
  echoes(scroller: HTMLElement): boolean;
}

function LatencySegmented<T extends string>({
  label,
  value,
  options,
  change,
}: {
  label: string;
  value: T;
  options: { value: T; label: string; title?: string }[];
  change(value: T): void;
}) {
  return (
    <div className="segmented" role="radiogroup" aria-label={label}>
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          role="radio"
          aria-checked={value === option.value}
          className={value === option.value ? 'active' : ''}
          title={option.title}
          onClick={() => change(option.value)}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

function compactAxisFormat(value: number, metric: LatencyMetric): string {
  if (metric === 'decodeTps') return `${Math.round(value)}/s`;
  if (value < 1_000) return `${Math.round(value)}ms`;
  if (value < 60_000)
    return `${(value / 1_000).toFixed(value < 10_000 ? 1 : 0).replace(/\.0$/, '')}s`;
  return `${Math.round(value / 60_000)}m`;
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

function bucketIndex(from: number, bucket: number, at: number) {
  return Math.round((at - from) / (bucket * 1_000));
}

function defaultSortForMetric(metric: LatencyMetric): {
  column: LatencySortColumn;
  descending: boolean;
} {
  return { column: 'p50', descending: metric === 'decodeTps' };
}

function retryPct(retried: number, n: number): number {
  return n > 0 ? Math.round((retried / n) * 100) : 0;
}

export function LatencySection({
  series,
  pages,
  chartKey,
  scroll,
  scope,
  window: windowId,
  metric,
  onMetric,
}: {
  series: AnalyticsSeries;
  pages: readonly Page[];
  chartKey: string;
  scroll: LatencyScroll;
  scope: Scope;
  window: WindowId;
  metric: LatencyMetric;
  onMetric(metric: LatencyMetric): void;
}) {
  const [route, setRoute] = useState<LatencyRouteFilter>('all');
  const [provider, setProvider] = useState<string>('all');
  const [host, setHost] = useState<string>('all');
  const [pinnedKey, setPinnedKey] = useState<string | null>(null);
  const [hoveredKey, setHoveredKey] = useState<string | null>(null);
  const [sort, setSort] = useState<{ column: LatencySortColumn; descending: boolean }>(() =>
    defaultSortForMetric(metric),
  );
  const [lastMetric, setLastMetric] = useState<LatencyMetric>(metric);
  if (lastMetric !== metric) {
    setLastMetric(metric);
    if (sort.column === 'p50') {
      setSort(defaultSortForMetric(metric));
    }
  }

  const options = useMemo(() => latencyFilterOptions(series, scope, pages), [series, scope, pages]);
  // Reset stored filters immediately when they leave the available options so
  // switching scope/window/hosts never silently reactivates a hidden selection.
  if (route !== 'all' && !options.routes.includes(route)) setRoute('all');
  if (provider !== 'all' && !options.providers.some((p) => p.id === provider)) setProvider('all');
  if (host !== 'all' && !options.hosts.some((h) => h.id === host)) setHost('all');
  const effectiveRoute: LatencyRouteFilter =
    route === 'all' || options.routes.includes(route) ? route : 'all';
  const effectiveProvider =
    provider === 'all' || options.providers.some((p) => p.id === provider) ? provider : 'all';
  const effectiveHost = host === 'all' || options.hosts.some((h) => h.id === host) ? host : 'all';

  const filters: LatencyFilters = useMemo(
    () => ({
      scope,
      host: effectiveHost,
      provider: effectiveProvider,
      route: effectiveRoute,
    }),
    [scope, effectiveHost, effectiveProvider, effectiveRoute],
  );

  const rawRows = useMemo(
    () => buildLatencyRows(series.latency, filters, metric),
    [series.latency, filters, metric],
  );
  const sortedRows = useMemo(
    () => sortLatencyRows(rawRows, sort.column, sort.descending),
    [rawRows, sort.column, sort.descending],
  );
  const barRows = useMemo(() => sortedRows.filter((row) => row.metricN > 0), [sortedRows]);
  // Clear pins whose row has zero samples for the active metric (e.g. a legacy row
  // pinned under TTFT when switching to First visible) so valid trends are never suppressed.
  const pinValid = pinnedKey !== null && barRows.some((row) => row.key === pinnedKey);
  if (pinnedKey !== null && !pinValid) setPinnedKey(null);
  const effectivePinned = pinValid ? pinnedKey : null;
  const hoveredRow = hoveredKey ? barRows.find((row) => row.key === hoveredKey) : undefined;

  const trend = useMemo(
    () => buildLatencyTrend(pages, series, rawRows, effectivePinned, filters, metric),
    [pages, series, rawRows, effectivePinned, filters, metric],
  );

  const metricInfo = LATENCY_METRICS.find((entry) => entry.id === metric) ?? LATENCY_METRICS[0];
  const barMax = useMemo(() => {
    let maxVal = 0;
    for (const row of barRows) {
      if (row.p50 !== undefined) maxVal = Math.max(maxVal, row.p50);
      if (row.p95 !== undefined) maxVal = Math.max(maxVal, row.p95);
    }
    return niceMax(maxVal);
  }, [barRows]);

  const toggleSort = (column: LatencySortColumn) => {
    setSort((current) => {
      if (current.column === column) return { column, descending: !current.descending };
      const defaultDesc =
        column === 'n' || column === 'decodeTps' || (column === 'p50' && metric === 'decodeTps');
      return { column, descending: defaultDesc };
    });
  };

  const togglePin = (key: string) => {
    setPinnedKey((current) => (current === key ? null : key));
  };

  if (!series.latency) {
    return (
      <section className="analytics-chart analytics-latency" aria-label="Model latency">
        <h3>Model latency</h3>
        <p className="muted analytics-empty">
          This host runs a build without model latency analytics.
        </p>
      </section>
    );
  }

  const hasAnySummary = (series.latency.summary?.length ?? 0) > 0;
  const hasAnyHistory = pages.some((page) => (page.series?.latency?.summary?.length ?? 0) > 0);
  const hasTrendData = trend.series.length > 0 && trend.max > 0;
  const missingHosts = series.latency.missing ?? [];
  const legacyEffort = series.latency.legacyMissingEffort ?? 0;
  const legacyVisible = series.latency.legacyMissingVisible ?? 0;
  const pinnedRow = effectivePinned
    ? barRows.find((row) => row.key === effectivePinned)
    : undefined;

  const columns: { id: LatencySortColumn; label: string; title?: string }[] = [
    { id: 'model', label: 'Model' },
    { id: 'effort', label: 'Effort' },
    { id: 'n', label: 'n', title: `Samples with ${metricInfo.shortLabel.toLowerCase()}` },
    { id: 'p50', label: 'p50', title: `Median ${metricInfo.shortLabel}` },
    { id: 'p90', label: 'p90', title: `90th percentile ${metricInfo.shortLabel}` },
    { id: 'p95', label: 'p95', title: `95th percentile ${metricInfo.shortLabel}` },
    { id: 'decodeTps', label: 'tok/s', title: 'Median decode throughput (output tokens/sec)' },
  ];

  const trendBlock = hasTrendData && (
    <div className="analytics-latency-trend">
      <div className="analytics-latency-subhead muted">
        <span>
          {pinnedRow
            ? `Trend · ${pinnedRow.model} · ${formatEffort(pinnedRow.effort)}${pinnedRow.disambiguatedProvider ? ` (${pinnedRow.disambiguatedProvider})` : ''} (p50 + p50–p95 band)`
            : trend.showBand
              ? `Trend · ${trend.series[0].label} (p50 + p50–p95 band)`
              : 'Trend · top models (p50)'}
        </span>
        {pinnedRow && (
          <button
            type="button"
            className="analytics-latency-unpin"
            onClick={() => setPinnedKey(null)}
          >
            Unpin
          </button>
        )}
      </div>
      <LatencyTrendChart key={chartKey} track={trend} scroll={scroll} metric={metric} />
    </div>
  );

  return (
    <section className="analytics-chart analytics-latency" aria-label="Model latency">
      <h3 className="analytics-latency-heading">
        <span>
          Model latency
          <span className="muted"> · {metricInfo.shortLabel}</span>
        </span>
        <LatencySegmented
          label="Latency metric"
          value={metric}
          options={LATENCY_METRICS.map((entry) => ({
            value: entry.id,
            label: entry.label,
            title: entry.shortLabel,
          }))}
          change={onMetric}
        />
      </h3>

      {(hasAnySummary || hasAnyHistory) && (
        <div className="analytics-latency-filters" role="group" aria-label="Latency filters">
          <LatencySegmented<LatencyRouteFilter>
            label="Route"
            value={effectiveRoute}
            options={[
              { value: 'all', label: 'All routes' },
              ...options.routes.map((r) => ({ value: r, label: formatRoute(r) })),
            ]}
            change={setRoute}
          />
          {options.providers.length >= 2 && (
            <LatencySegmented
              label="Provider"
              value={effectiveProvider}
              options={[
                { value: 'all', label: 'All providers' },
                ...options.providers.map((p) => ({ value: p.id, label: p.name })),
              ]}
              change={setProvider}
            />
          )}
          {options.hosts.length >= 2 && (
            <LatencySegmented
              label="Latency host"
              value={effectiveHost}
              options={[
                { value: 'all', label: 'All hosts' },
                ...options.hosts.map((h) => ({ value: h.id, label: h.name })),
              ]}
              change={setHost}
            />
          )}
        </div>
      )}

      {!hasAnySummary ? (
        <>
          <p className="muted analytics-empty">No completed model calls in {windowId}.</p>
          {trendBlock}
        </>
      ) : sortedRows.length === 0 ? (
        <>
          <p className="muted analytics-empty">No matching model calls for the selected filters.</p>
          {trendBlock}
        </>
      ) : (
        <>
          {barRows.length > 0 ? (
            <div
              className="analytics-latency-bars"
              aria-label={`Model latency distribution (${metricInfo.shortLabel})`}
              onMouseLeave={() => setHoveredKey(null)}
            >
              {hoveredRow && <LatencyBarTooltip row={hoveredRow} metric={metric} />}
              <div className="analytics-latency-bar-list">
                {barRows.map((row) => {
                  const pinned = effectivePinned === row.key;
                  const x50 =
                    row.p50 !== undefined
                      ? Math.max(0, Math.min(1000, (row.p50 / barMax) * 1000))
                      : 0;
                  const x90 =
                    row.p90 !== undefined
                      ? Math.max(0, Math.min(1000, (row.p90 / barMax) * 1000))
                      : undefined;
                  const x95 =
                    row.p95 !== undefined
                      ? Math.max(0, Math.min(1000, (row.p95 / barMax) * 1000))
                      : undefined;
                  return (
                    <button
                      key={row.key}
                      type="button"
                      className="analytics-latency-row"
                      data-latency-row={row.key}
                      data-pinned={pinned || undefined}
                      data-low-sample={row.lowSample || undefined}
                      aria-pressed={pinned}
                      onMouseEnter={() => setHoveredKey(row.key)}
                      onFocus={() => setHoveredKey(row.key)}
                      onBlur={() => setHoveredKey((cur) => (cur === row.key ? null : cur))}
                      onClick={() => togglePin(row.key)}
                    >
                      <span className="analytics-latency-row-head">
                        <span className="analytics-latency-row-name">
                          <span className="analytics-swatch" style={{ background: row.color }} />
                          <span className="analytics-latency-model">{row.model}</span>
                          <span className="analytics-latency-effort">
                            {formatEffort(row.effort)}
                          </span>
                          {row.disambiguatedProvider && (
                            <span className="analytics-latency-provider">
                              {row.disambiguatedProvider}
                            </span>
                          )}
                        </span>
                        <span className="analytics-latency-row-metrics">
                          <span className="analytics-latency-readout">
                            {formatMetricValue(row.p50, metric)}
                            {row.p95 !== undefined && (
                              <span className="muted">
                                {' '}
                                · p95 {formatMetricValue(row.p95, metric)}
                              </span>
                            )}
                          </span>
                          <span
                            className={`analytics-latency-n${row.lowSample ? ' analytics-low-sample' : ''}`}
                            data-low-sample={row.lowSample || undefined}
                            title={
                              row.lowSample
                                ? `Few samples (n < ${LOW_SAMPLE_THRESHOLD}); tail percentiles may be noisy`
                                : `${row.metricN} samples`
                            }
                          >
                            n={row.metricN}
                          </span>
                        </span>
                      </span>
                      <svg
                        className="analytics-latency-bar-svg"
                        width="100%"
                        height="12"
                        viewBox="0 0 1000 12"
                        preserveAspectRatio="none"
                        aria-hidden="true"
                      >
                        <rect
                          className="analytics-latency-track"
                          x={0}
                          y={4}
                          width={1000}
                          height={4}
                          rx={2}
                        />
                        {x95 !== undefined && x95 > x50 && (
                          <rect
                            className="analytics-latency-range"
                            x={x50}
                            y={2}
                            width={Math.max(2, x95 - x50)}
                            height={8}
                            rx={2}
                            fill={row.color}
                            opacity={row.lowSample ? 0.16 : 0.28}
                          />
                        )}
                        <rect
                          className="analytics-latency-p50"
                          x={0}
                          y={3}
                          width={Math.max(3, x50)}
                          height={6}
                          rx={2}
                          fill={row.color}
                          opacity={row.lowSample ? 0.72 : 1}
                        />
                        {x90 !== undefined && (
                          <line
                            className="analytics-latency-tick-p90"
                            x1={x90}
                            x2={x90}
                            y1={1}
                            y2={11}
                            stroke={row.color}
                            strokeWidth={2.5}
                            opacity={row.lowSample ? 0.45 : 0.85}
                          />
                        )}
                        {x95 !== undefined && (
                          <line
                            className="analytics-latency-tick-p95"
                            x1={x95}
                            x2={x95}
                            y1={2}
                            y2={10}
                            stroke={row.color}
                            strokeWidth={2}
                            opacity={row.lowSample ? 0.4 : 0.7}
                          />
                        )}
                      </svg>
                    </button>
                  );
                })}
              </div>
              <div className="analytics-latency-bar-axis muted" aria-hidden="true">
                <span>0</span>
                <span>{formatMetricValue(barMax / 2, metric)}</span>
                <span>{formatMetricValue(barMax, metric)}</span>
              </div>
              <p className="muted analytics-latency-bar-legend">
                Solid bar: p50 · Shaded: p50–p95 · Tick: p90 · Click a row to pin its trend.
              </p>
            </div>
          ) : (
            <p className="muted analytics-empty">
              No calls in {windowId} recorded {metricInfo.shortLabel.toLowerCase()}.
            </p>
          )}

          {trendBlock}

          <div className="analytics-latency-table-wrap">
            <table
              className="analytics-table analytics-latency-table"
              aria-label="Model latency summary"
            >
              <thead>
                <tr>
                  {columns.map((col) => (
                    <th
                      key={col.id}
                      scope="col"
                      data-column={col.id}
                      aria-sort={
                        sort.column !== col.id
                          ? undefined
                          : sort.descending
                            ? 'descending'
                            : 'ascending'
                      }
                    >
                      <button
                        type="button"
                        className="analytics-sort-button"
                        title={col.title}
                        onClick={() => toggleSort(col.id)}
                      >
                        {col.label}
                      </button>
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {sortedRows.map((row) => {
                  const pinned = effectivePinned === row.key;
                  const pct = retryPct(row.retried, row.n);
                  return (
                    <tr
                      key={row.key}
                      data-latency-table-row={row.key}
                      data-pinned={pinned || undefined}
                      onClick={() => row.metricN > 0 && togglePin(row.key)}
                    >
                      <td
                        className="analytics-latency-model-cell"
                        title={`${row.model} · ${row.providerNames.join(', ')} (${row.routes.map(formatRoute).join(', ')})`}
                      >
                        <span className="analytics-latency-table-primary">
                          <span className="analytics-swatch" style={{ background: row.color }} />
                          <span className="analytics-latency-table-model">{row.model}</span>
                        </span>
                        {row.disambiguatedProvider && (
                          <span className="analytics-latency-table-sub muted">
                            {row.disambiguatedProvider}
                          </span>
                        )}
                      </td>
                      <td>{formatEffort(row.effort)}</td>
                      <td>
                        <span
                          className={row.lowSample ? 'analytics-low-sample' : undefined}
                          data-low-sample={row.lowSample || undefined}
                          title={
                            row.lowSample
                              ? `Few samples (n < ${LOW_SAMPLE_THRESHOLD}); tail percentiles may be noisy`
                              : `${row.metricN} samples (${row.n} calls)`
                          }
                        >
                          {row.metricN}
                        </span>
                        {row.retried > 0 && (
                          <span
                            className="analytics-latency-retry muted"
                            title={`${row.retried} of ${row.n} calls retried (${pct}%)`}
                          >
                            {` ${row.retried}↻`}
                          </span>
                        )}
                      </td>
                      <td>{formatMetricValue(row.p50, metric)}</td>
                      <td className={row.lowSample ? 'analytics-latency-muted-tail' : undefined}>
                        {row.p90 !== undefined ? formatMetricValue(row.p90, metric) : '—'}
                      </td>
                      <td className={row.lowSample ? 'analytics-latency-muted-tail' : undefined}>
                        {row.p95 !== undefined ? formatMetricValue(row.p95, metric) : '—'}
                      </td>
                      <td>
                        {row.decodeTpsP50 !== undefined ? formatDecodeTps(row.decodeTpsP50) : '—'}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </>
      )}

      {missingHosts.length > 0 && (
        <p className="muted analytics-note">
          Not counted: {missingHosts.join(', ')}, which run a build without latency analytics.
        </p>
      )}
      {legacyEffort > 0 && (
        <p className="muted analytics-note">
          {legacyEffort.toLocaleString()} earlier {legacyEffort === 1 ? 'call' : 'calls'} without
          recorded effort {legacyEffort === 1 ? 'is' : 'are'} grouped under —.
        </p>
      )}
      {metric === 'firstVisible' && legacyVisible > 0 && (
        <p className="muted analytics-note">
          {legacyVisible.toLocaleString()} earlier {legacyVisible === 1 ? 'call' : 'calls'} did not
          record first-visible timestamps and {legacyVisible === 1 ? 'is' : 'are'} excluded from
          this view.
        </p>
      )}
    </section>
  );
}

function LatencyBarTooltip({ row, metric }: { row: LatencyRow; metric: LatencyMetric }) {
  const pct = retryPct(row.retried, row.n);
  return (
    <div className="analytics-tooltip analytics-latency-tooltip" role="tooltip">
      <strong>
        {row.model} · {formatEffort(row.effort)}
      </strong>
      <span className="muted">
        {row.providerNames.join(', ')} ({row.routes.map(formatRoute).join(', ')})
      </span>
      <span>
        p50 {formatMetricValue(row.p50, metric)}
        {row.p90 !== undefined ? ` · p90 ${formatMetricValue(row.p90, metric)}` : ''}
        {row.p95 !== undefined ? ` · p95 ${formatMetricValue(row.p95, metric)}` : ''}
      </span>
      <span className="muted">
        Mean {formatMetricValue(row.mean, metric)} · n={row.metricN}
        {row.retried > 0 ? ` · ${row.retried} retried (${pct}%)` : ''}
      </span>
      {row.lowSample && (
        <span className="analytics-low-sample-note">
          Low sample count (n &lt; {LOW_SAMPLE_THRESHOLD})
        </span>
      )}
    </div>
  );
}

function LatencyTrendChart({
  track,
  scroll,
  metric,
}: {
  track: LatencyTrendTrack;
  scroll: LatencyScroll;
  metric: LatencyMetric;
}) {
  const scroller = useRef<HTMLDivElement>(null);
  const placed = useRef<{
    from: number;
    bucket: number;
    zone: number;
    bar: number;
    page: number;
  }>(undefined);
  const [width, setWidth] = useState(0);
  const [hovered, setHover] = useState<number>();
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

  const bar = Math.max(MIN_BAR, width / Math.max(1, track.live));
  const total = Math.round(bar * track.count);
  const zone = scroll.earlier ? EARLIER_WIDTH : 0;
  const pinned = scroll.visible === undefined;
  const size = track.bucket * 1_000;
  const startOf = (index: number) => bucketStart(track.from, track.bucket, index);
  const pinnedAt = useRef<number>(undefined);
  const page = Math.max(1, Math.ceil(width / bar));
  const anchored = () => {
    const { bucket, into } = scroll.placed();
    return bucketIndex(track.from, track.bucket, bucket) + into;
  };
  const rangeAt = (position: number) => {
    const block = Math.floor(Math.max(0, position) / page) * page;
    return {
      from: startOf(Math.min(block, Math.max(0, track.count - 1))),
      to: startOf(Math.min(track.count, block + 2 * page)),
    };
  };

  useLayoutEffect(() => {
    const element = scroller.current;
    const before = placed.current;
    placed.current = { from: track.from, bucket: track.bucket, zone, bar, page };
    if (!element) return;
    if (pinned) {
      if (element.scrollLeft >= element.scrollWidth - element.clientWidth - 1)
        pinnedAt.current = element.scrollLeft;
      else if (
        pinnedAt.current === undefined ||
        Math.abs(element.scrollLeft - pinnedAt.current) < 1
      ) {
        scroll.scrollTo(element, element.scrollWidth);
        pinnedAt.current = element.scrollLeft;
      }
      return;
    }
    pinnedAt.current = undefined;
    if (before?.bucket !== track.bucket) return;
    if (before.from !== track.from || before.zone !== zone || before.bar !== bar)
      scroll.scrollTo(element, zone + anchored() * bar);
    if (before.page !== page) scroll.onVisible(rangeAt(anchored()));
  });

  const at = Math.floor(Math.max(0, pinned ? track.count - page : anchored()));
  const first = Math.max(0, at - page);
  const last = Math.min(track.count, at + 2 * page);
  const max = niceMax(track.max);
  const yOf = (value: number) => TREND_HEIGHT - (value / max) * TREND_HEIGHT;
  const xCenter = (index: number) => (index + 0.5) * bar;
  const every = tickEvery(track.bucket, bar);
  const local = (t: number) => t - new Date(t).getTimezoneOffset() * 60_000;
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

  // Build gap-breaking paths for each series inside `[first, last)`.
  const rendered = track.series.map((s) => {
    const p50Segments: string[] = [];
    const p95Segments: string[] = [];
    const bandPolygons: string[] = [];
    const dots: { x: number; y: number }[] = [];

    let curP50: { idx: number; val: number }[] = [];
    let curBand: { idx: number; low: number; high: number }[] = [];

    const flushP50 = () => {
      if (curP50.length === 1) {
        dots.push({ x: xCenter(curP50[0].idx), y: yOf(curP50[0].val) });
      } else if (curP50.length > 1) {
        p50Segments.push(
          curP50
            .map(
              (pt, i) =>
                `${i === 0 ? 'M' : 'L'}${xCenter(pt.idx).toFixed(1)},${yOf(pt.val).toFixed(1)}`,
            )
            .join(''),
        );
      }
      curP50 = [];
    };

    const flushBand = () => {
      if (curBand.length >= 2) {
        p95Segments.push(
          curBand
            .map(
              (pt, i) =>
                `${i === 0 ? 'M' : 'L'}${xCenter(pt.idx).toFixed(1)},${yOf(pt.high).toFixed(1)}`,
            )
            .join(''),
        );
        const top = curBand
          .map((pt) => `${xCenter(pt.idx).toFixed(1)},${yOf(pt.high).toFixed(1)}`)
          .join(' ');
        const bottom = [...curBand]
          .reverse()
          .map((pt) => `${xCenter(pt.idx).toFixed(1)},${yOf(pt.low).toFixed(1)}`)
          .join(' ');
        bandPolygons.push(`${top} ${bottom}`);
      }
      curBand = [];
    };

    for (let idx = first; idx < last; idx++) {
      const pt = trendPointAt(s, idx);
      if (pt?.p50 !== undefined) {
        curP50.push({ idx, val: pt.p50 });
        if (track.showBand && pt.p95 !== undefined) {
          curBand.push({ idx, low: pt.p50, high: pt.p95 });
        } else {
          flushBand();
        }
      } else {
        flushP50();
        flushBand();
      }
    }
    flushP50();
    flushBand();
    return {
      key: s.key,
      label: s.label,
      color: s.color,
      p50Path: p50Segments.join(''),
      p95Path: p95Segments.join(''),
      bandPolygons,
      dots,
    };
  });

  const hoverEntries =
    hover === undefined
      ? []
      : track.series
          .map((s) => ({ series: s, point: trendPointAt(s, hover) }))
          .filter(
            (
              entry,
            ): entry is { series: typeof entry.series; point: NonNullable<typeof entry.point> } =>
              Boolean(entry.point && entry.point.n > 0),
          );

  const metricLabel = LATENCY_METRICS.find((m) => m.id === metric)?.shortLabel ?? metric;
  return (
    <>
      <div className="analytics-plot">
        <div className="analytics-axis" style={{ width: AXIS_WIDTH, height: TREND_HEIGHT }}>
          <span style={{ top: 0 }}>{compactAxisFormat(max, metric)}</span>
          <span style={{ top: TREND_HEIGHT / 2 }}>{compactAxisFormat(max / 2, metric)}</span>
          <span style={{ top: TREND_HEIGHT }}>0</span>
        </div>
        <div
          ref={scroller}
          className="analytics-scroll"
          onMouseLeave={() => setHover(undefined)}
          onScroll={(event) => {
            const element = event.currentTarget;
            if (scroll.echoes(element)) return;
            const end = element.scrollLeft + element.clientWidth >= element.scrollWidth - 2;
            if (end) pinnedAt.current = element.scrollLeft;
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
                style={{ width: zone, height: TREND_HEIGHT }}
              >
                {scroll.earlier === 'loading' ? 'Loading…' : 'Earlier'}
              </div>
            )}
            <svg
              width={total}
              height={TREND_HEIGHT + 16}
              role="img"
              aria-label={`${metricLabel} trend per ${BUCKETS.find((entry) => entry.seconds === track.bucket)?.label ?? `${track.bucket}s`} bucket`}
            >
              <line
                className="analytics-grid"
                x1={0}
                x2={total}
                y1={TREND_HEIGHT / 2}
                y2={TREND_HEIGHT / 2}
              />
              <line
                className="analytics-baseline"
                x1={0}
                x2={total}
                y1={TREND_HEIGHT}
                y2={TREND_HEIGHT}
              />
              {track.unread
                .filter((u) => u.start < last && u.start + u.count > first)
                .map((u) => {
                  const s = Math.max(first, u.start);
                  const e = Math.min(last, u.start + u.count);
                  return (
                    <rect
                      key={`unread-${u.start}`}
                      className="analytics-unread"
                      x={s * bar}
                      y={0}
                      width={(e - s) * bar}
                      height={TREND_HEIGHT}
                    />
                  );
                })}
              {rendered.map((item) => (
                <g key={item.key} data-trend-series={item.key}>
                  {item.bandPolygons.map((pts, idx) => (
                    <polygon
                      key={`band-${idx}`}
                      className="analytics-latency-band"
                      points={pts}
                      fill={item.color}
                      fillOpacity={0.16}
                    />
                  ))}
                  {item.p95Path && (
                    <path
                      className="analytics-latency-p95-line"
                      d={item.p95Path}
                      fill="none"
                      stroke={item.color}
                      strokeWidth={1.2}
                      strokeDasharray="3 3"
                      opacity={0.75}
                    />
                  )}
                  {item.p50Path && (
                    <path
                      className="analytics-latency-p50-line"
                      d={item.p50Path}
                      fill="none"
                      stroke={item.color}
                      strokeWidth={1.75}
                    />
                  )}
                  {item.dots.map((dot, idx) => (
                    <circle key={`dot-${idx}`} cx={dot.x} cy={dot.y} r={2.4} fill={item.color} />
                  ))}
                </g>
              ))}
              {ticks.map((index) => (
                <text
                  key={index}
                  className="analytics-tick"
                  x={index * bar + 2}
                  y={TREND_HEIGHT + 13}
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
                  height={TREND_HEIGHT}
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
            {hoverEntries.length === 0 ? (
              <span className="muted">No calls in this bucket</span>
            ) : (
              hoverEntries.map(({ series: s, point }) => (
                <span key={s.key}>
                  <span className="analytics-swatch" style={{ background: s.color }} />
                  {s.label}: {formatMetricValue(point.p50, metric)}
                  {point.p95 !== undefined ? ` (p95 ${formatMetricValue(point.p95, metric)})` : ''}
                  {` · n=${point.n}`}
                </span>
              ))
            )}
          </div>
        )}
      </div>
      <ul className="analytics-legend" aria-label="Latency trend series">
        {track.series.map((s) => (
          <li key={s.key}>
            <span className="analytics-swatch" style={{ background: s.color }} />
            {s.label}
          </li>
        ))}
        {track.showBand && (
          <li>
            <span className="analytics-swatch analytics-latency-p95-swatch" />
            p95 band
          </li>
        )}
      </ul>
    </>
  );
}

export { formatDurationMs };
