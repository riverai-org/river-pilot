import type {
  AnalyticsLatency,
  AnalyticsSeries,
  LatencyBucket,
  LatencyCell,
  LatencyHistogram,
  LatencyRouteKind,
} from './types';
import type { Page, Scope } from './analyticsSeries';

export const LATENCY_SUMMARY_GAMMA = 1.02;
export const LATENCY_BUCKET_GAMMA = 1.05;
/** Scale factor used by `analytics::DECODE_TPS_SCALE` when encoding tok/s in `LogHistogram`. */
export const DECODE_TPS_SCALE = 10;
/** Rows with fewer than this many samples show a low-sample warning indicator. */
export const LOW_SAMPLE_THRESHOLD = 10;
/** Minimum samples required before showing tail percentiles (`p90` / `p95`). */
export const TAIL_PERCENTILE_MIN_N = 3;
/** Maximum unpinned lines drawn simultaneously on the trend chart. */
export const MAX_TREND_SERIES = 4;

export type LatencyMetric = 'ttft' | 'firstVisible' | 'total' | 'decodeTps';
export type LatencyRouteFilter = 'all' | LatencyRouteKind;
export type LatencySortColumn = 'model' | 'effort' | 'n' | 'p50' | 'p90' | 'p95' | 'decodeTps';

export const LATENCY_METRICS: readonly {
  id: LatencyMetric;
  label: string;
  shortLabel: string;
  unit: string;
  higherIsBetter: boolean;
}[] = [
  { id: 'ttft', label: 'TTFT', shortLabel: 'TTFT', unit: 'ms', higherIsBetter: false },
  {
    id: 'firstVisible',
    label: 'First visible',
    shortLabel: 'First visible',
    unit: 'ms',
    higherIsBetter: false,
  },
  { id: 'total', label: 'Total', shortLabel: 'Total time', unit: 'ms', higherIsBetter: false },
  {
    id: 'decodeTps',
    label: 'tok/s',
    shortLabel: 'Decode tok/s',
    unit: 'tok/s',
    higherIsBetter: true,
  },
];

const EFFORT_ORDER: Record<string, number> = {
  minimal: 1,
  low: 2,
  medium: 3,
  high: 4,
  xhigh: 5,
  max: 6,
};

const PALETTE_COUNT = 14;
export const seriesColor = (index: number) => `var(--warp-${index % PALETTE_COUNT})`;

export function emptyHistogram(): LatencyHistogram {
  return { count: 0, min: 0, max: 0, sum: 0, bins: [] };
}

/** Geometric midpoint of `bin`, mirroring Rust `LogHistogram::bin_midpoint`. */
export function binMidpoint(bin: number, gamma: number): number {
  return bin === 0 ? 0 : gamma ** (bin - 0.5);
}

/** Associative merge of two `LogHistogram`s recorded with the same `gamma`. */
export function mergeHistograms(
  a: LatencyHistogram | undefined,
  b: LatencyHistogram | undefined,
): LatencyHistogram {
  if (!a || a.count === 0) {
    if (!b || b.count === 0) return emptyHistogram();
    return {
      count: b.count,
      min: b.min,
      max: b.max,
      sum: b.sum,
      bins: b.bins ? b.bins.map(([bin, count]) => [bin, count] as [number, number]) : [],
    };
  }
  if (!b || b.count === 0) {
    return {
      count: a.count,
      min: a.min,
      max: a.max,
      sum: a.sum,
      bins: a.bins ? a.bins.map(([bin, count]) => [bin, count] as [number, number]) : [],
    };
  }
  const left = a.bins ?? [];
  const right = b.bins ?? [];
  const bins: [number, number][] = [];
  let i = 0;
  let j = 0;
  while (i < left.length && j < right.length) {
    const [lb, lc] = left[i];
    const [rb, rc] = right[j];
    if (lb < rb) {
      bins.push([lb, lc]);
      i += 1;
    } else if (rb < lb) {
      bins.push([rb, rc]);
      j += 1;
    } else {
      bins.push([lb, lc + rc]);
      i += 1;
      j += 1;
    }
  }
  while (i < left.length) {
    bins.push([left[i][0], left[i][1]]);
    i += 1;
  }
  while (j < right.length) {
    bins.push([right[j][0], right[j][1]]);
    j += 1;
  }
  return {
    count: a.count + b.count,
    min: Math.min(a.min, b.min),
    max: Math.max(a.max, b.max),
    sum: a.sum + b.sum,
    bins,
  };
}

/** Quantile estimate `p` in `[0, 1]`, clamped to `[min, max]`, mirroring Rust `LogHistogram::quantile`. */
export function histogramQuantile(
  histogram: LatencyHistogram | undefined,
  p: number,
  gamma: number,
): number | undefined {
  if (!histogram || histogram.count === 0) return undefined;
  const clamped = Math.max(0, Math.min(1, p));
  if (clamped <= 0) return histogram.min;
  if (clamped >= 1) return histogram.max;
  const target = Math.max(1, Math.ceil(clamped * histogram.count));
  const bins = histogram.bins ?? [];
  let seen = 0;
  for (const [bin, count] of bins) {
    seen += count;
    if (seen >= target) {
      const estimate = binMidpoint(bin, gamma);
      return Math.max(histogram.min, Math.min(histogram.max, estimate));
    }
  }
  return histogram.max;
}

export function histogramMean(histogram: LatencyHistogram | undefined): number | undefined {
  if (!histogram || histogram.count === 0) return undefined;
  return histogram.sum / histogram.count;
}

/** Joins `older`'s latency buckets followed by `newer`'s (used by `joinSeries` when merging scrollback pages). */
export function joinLatency(
  older: AnalyticsLatency | undefined,
  olderCount: number,
  newer: AnalyticsLatency | undefined,
): AnalyticsLatency | undefined {
  if (!older && !newer) return undefined;
  if (!older) {
    return {
      summaryGamma: newer!.summaryGamma ?? LATENCY_SUMMARY_GAMMA,
      bucketGamma: newer!.bucketGamma ?? LATENCY_BUCKET_GAMMA,
      summary: (newer!.summary ?? []).map((cell) => ({ ...cell })),
      buckets: (newer!.buckets ?? []).map((entry) => ({
        ...entry,
        bucket: entry.bucket + olderCount,
      })),
      missing: newer!.missing ? [...newer!.missing] : [],
      legacyMissingEffort: newer!.legacyMissingEffort ?? 0,
      legacyMissingVisible: newer!.legacyMissingVisible ?? 0,
    };
  }
  if (!newer) {
    return {
      summaryGamma: older.summaryGamma ?? LATENCY_SUMMARY_GAMMA,
      bucketGamma: older.bucketGamma ?? LATENCY_BUCKET_GAMMA,
      summary: (older.summary ?? []).map((cell) => ({ ...cell })),
      buckets: (older.buckets ?? []).map((entry) => ({ ...entry })),
      missing: older.missing ? [...older.missing] : [],
      legacyMissingEffort: older.legacyMissingEffort ?? 0,
      legacyMissingVisible: older.legacyMissingVisible ?? 0,
    };
  }
  const summaryGamma = newer.summaryGamma ?? older.summaryGamma ?? LATENCY_SUMMARY_GAMMA;
  const bucketGamma = newer.bucketGamma ?? older.bucketGamma ?? LATENCY_BUCKET_GAMMA;
  const cellKey = (cell: LatencyCell) =>
    [
      cell.host,
      cell.provider,
      cell.providerName,
      cell.route,
      cell.model,
      cell.effort ?? '',
      cell.subagent ? '1' : '0',
    ].join('\u0000');
  const indexByKey = new Map<string, number>();
  const summary: LatencyCell[] = [];
  const addCell = (cell: LatencyCell): number => {
    const key = cellKey(cell);
    const existing = indexByKey.get(key);
    if (existing === undefined) {
      const index = summary.length;
      indexByKey.set(key, index);
      summary.push({
        ...cell,
        ttft: mergeHistograms(cell.ttft, undefined),
        firstVisible: mergeHistograms(cell.firstVisible, undefined),
        total: mergeHistograms(cell.total, undefined),
        decodeTps: mergeHistograms(cell.decodeTps, undefined),
      });
      return index;
    }
    const target = summary[existing];
    target.n += cell.n;
    target.retried = (target.retried ?? 0) + (cell.retried ?? 0);
    target.ttft = mergeHistograms(target.ttft, cell.ttft);
    target.firstVisible = mergeHistograms(target.firstVisible, cell.firstVisible);
    target.total = mergeHistograms(target.total, cell.total);
    target.decodeTps = mergeHistograms(target.decodeTps, cell.decodeTps);
    return existing;
  };
  const olderMap = (older.summary ?? []).map(addCell);
  const newerMap = (newer.summary ?? []).map(addCell);
  const buckets: LatencyBucket[] = [];
  for (const entry of older.buckets ?? []) {
    const mapped = olderMap[entry.cell];
    if (mapped !== undefined) buckets.push({ ...entry, cell: mapped });
  }
  for (const entry of newer.buckets ?? []) {
    const mapped = newerMap[entry.cell];
    if (mapped !== undefined)
      buckets.push({ ...entry, bucket: entry.bucket + olderCount, cell: mapped });
  }
  const missing = [...new Set([...(older.missing ?? []), ...(newer.missing ?? [])])];
  return {
    summaryGamma,
    bucketGamma,
    summary,
    buckets,
    missing,
    legacyMissingEffort: (older.legacyMissingEffort ?? 0) + (newer.legacyMissingEffort ?? 0),
    legacyMissingVisible: (older.legacyMissingVisible ?? 0) + (newer.legacyMissingVisible ?? 0),
  };
}

export interface LatencyFilters {
  scope: Scope;
  host: string; // 'all' or host id
  provider: string; // 'all' or provider id
  route: LatencyRouteFilter;
}

export interface LatencyFilterOptions {
  providers: { id: string; name: string; count: number }[];
  routes: LatencyRouteKind[];
  hosts: { id: string; name: string }[];
}

/** Dynamic provider, route, and host options derived from the current window & loaded history. */
export function latencyFilterOptions(
  series: AnalyticsSeries,
  scope: Scope,
  pages: readonly Page[] = [],
): LatencyFilterOptions {
  const byProvider = new Map<string, { id: string; name: string; count: number }>();
  const routeSet = new Set<LatencyRouteKind>();
  const consume = (source: AnalyticsSeries | undefined) => {
    for (const cell of source?.latency?.summary ?? []) {
      if (scope !== 'all' && (scope === 'sub') !== cell.subagent) continue;
      routeSet.add(cell.route);
      const existing = byProvider.get(cell.provider);
      if (existing) existing.count += cell.n;
      else
        byProvider.set(cell.provider, {
          id: cell.provider,
          name: cell.providerName,
          count: cell.n,
        });
    }
  };
  consume(series);
  for (const page of pages) consume(page.series);
  const providers = [...byProvider.values()].sort(
    (a, b) => b.count - a.count || a.name.localeCompare(b.name),
  );
  const routes: LatencyRouteKind[] = ['gateway', 'direct'];
  if (routeSet.has('local')) routes.push('local');
  const hosts = (series.hosts ?? [])
    .filter((entry) => entry.included)
    .map((entry) => ({ id: entry.host, name: entry.name }));
  return { providers, routes, hosts };
}

export function cellMatchesFilters(cell: LatencyCell, filters: LatencyFilters): boolean {
  if (filters.scope !== 'all' && (filters.scope === 'sub') !== cell.subagent) return false;
  if (filters.host !== 'all' && cell.host !== filters.host) return false;
  if (filters.provider !== 'all' && cell.provider !== filters.provider) return false;
  if (filters.route !== 'all' && cell.route !== filters.route) return false;
  return true;
}

function metricHistogramOf(
  source: Pick<LatencyCell, 'ttft' | 'firstVisible' | 'total' | 'decodeTps'>,
  metric: LatencyMetric,
): LatencyHistogram | undefined {
  return source[metric];
}

function metricScale(metric: LatencyMetric): number {
  return metric === 'decodeTps' ? DECODE_TPS_SCALE : 1;
}

function mepKeyOf(model: string, effort: string | null | undefined, provider: string): string {
  return `${model}\u0000${effort ?? ''}\u0000${provider}`;
}

export interface LatencyRow {
  /** Stable group key (`model\0effort\0provider`, unique for every row under Q2 Option A). */
  key: string;
  model: string;
  effort: string | null;
  provider: string;
  /** Non-null when > 1 provider served this `(model, effort)` in the filtered view (Q2 Option A). */
  disambiguatedProvider: string | null;
  /** All distinct provider names represented in this row (for tooltips). */
  providerNames: string[];
  /** All distinct routes represented in this row (for tooltips). */
  routes: LatencyRouteKind[];
  /** Total qualifying calls in this row (`total.count`). */
  n: number;
  /** Sample count for the currently active metric. */
  metricN: number;
  /** Retried call count (`attempts > 1`). */
  retried: number;
  /** Active metric percentiles (ms for latencies, tok/s for `decodeTps`). */
  p50?: number;
  p90?: number;
  p95?: number;
  mean?: number;
  /** Median decode tok/s across the row (always computed for the table's `tok/s` column). */
  decodeTpsP50?: number;
  /** Low-sample warning (`metricN < LOW_SAMPLE_THRESHOLD`). */
  lowSample: boolean;
  /** Whether tail percentiles (`p90` / `p95`) have enough samples (`metricN >= TAIL_PERCENTILE_MIN_N`). */
  hasTail: boolean;
  /** Stable accent color variable. */
  color: string;
}

/**
 * Filters and merges `series.latency.summary` cells into display rows for the
 * range-bar chart and sortable summary table. Automatically splits by provider
 * whenever > 1 provider served the same `(model, effort)` in the filtered view
 * (Q2 Option A). Every resulting row maps 1-to-1 to a `(model, effort, provider)` tuple.
 */
export function buildLatencyRows(
  latency: AnalyticsLatency | undefined,
  filters: LatencyFilters,
  metric: LatencyMetric,
): LatencyRow[] {
  const cells = (latency?.summary ?? []).filter((cell) => cellMatchesFilters(cell, filters));
  if (!cells.length) return [];
  const gamma = latency?.summaryGamma ?? LATENCY_SUMMARY_GAMMA;

  // Detect which `(model, effort)` pairs were served by > 1 provider in the filtered view.
  const providersPerModelEffort = new Map<string, Set<string>>();
  for (const cell of cells) {
    const meKey = `${cell.model}\u0000${cell.effort ?? ''}`;
    let set = providersPerModelEffort.get(meKey);
    if (!set) {
      set = new Set();
      providersPerModelEffort.set(meKey, set);
    }
    set.add(cell.provider);
  }

  interface Acc {
    key: string;
    model: string;
    effort: string | null;
    provider: string;
    disambiguatedProvider: string | null;
    providerNames: Set<string>;
    routes: Set<LatencyRouteKind>;
    n: number;
    retried: number;
    metricHist: LatencyHistogram;
    decodeHist: LatencyHistogram;
  }

  const groups = new Map<string, Acc>();
  for (const cell of cells) {
    const meKey = `${cell.model}\u0000${cell.effort ?? ''}`;
    const split = (providersPerModelEffort.get(meKey)?.size ?? 0) > 1;
    const key = mepKeyOf(cell.model, cell.effort, cell.provider);
    let acc = groups.get(key);
    if (!acc) {
      acc = {
        key,
        model: cell.model,
        effort: cell.effort ?? null,
        provider: cell.provider,
        disambiguatedProvider: split ? cell.providerName : null,
        providerNames: new Set(),
        routes: new Set(),
        n: 0,
        retried: 0,
        metricHist: emptyHistogram(),
        decodeHist: emptyHistogram(),
      };
      groups.set(key, acc);
    }
    acc.providerNames.add(cell.providerName);
    acc.routes.add(cell.route);
    acc.n += cell.n;
    acc.retried += cell.retried ?? 0;
    acc.metricHist = mergeHistograms(acc.metricHist, metricHistogramOf(cell, metric));
    acc.decodeHist = mergeHistograms(acc.decodeHist, cell.decodeTps);
  }

  // Assign deterministic colors by call count descending, then key, so colors stay stable across metric toggles.
  const orderedForColor = [...groups.values()].sort(
    (a, b) => b.n - a.n || a.key.localeCompare(b.key),
  );
  const colorByKey = new Map<string, string>();
  orderedForColor.forEach((entry, index) => colorByKey.set(entry.key, seriesColor(index)));

  const scale = metricScale(metric);
  const unscale = (value: number | undefined) => (value === undefined ? undefined : value / scale);
  const unscaleTps = (value: number | undefined) =>
    value === undefined ? undefined : value / DECODE_TPS_SCALE;

  return [...groups.values()].map((acc) => {
    const metricN = acc.metricHist.count;
    const hasTail = metricN >= TAIL_PERCENTILE_MIN_N;
    return {
      key: acc.key,
      model: acc.model,
      effort: acc.effort,
      provider: acc.provider,
      disambiguatedProvider: acc.disambiguatedProvider,
      providerNames: [...acc.providerNames].sort(),
      routes: [...acc.routes].sort(),
      n: acc.n,
      metricN,
      retried: acc.retried,
      p50: unscale(histogramQuantile(acc.metricHist, 0.5, gamma)),
      p90: hasTail ? unscale(histogramQuantile(acc.metricHist, 0.9, gamma)) : undefined,
      p95: hasTail ? unscale(histogramQuantile(acc.metricHist, 0.95, gamma)) : undefined,
      mean: unscale(histogramMean(acc.metricHist)),
      decodeTpsP50: unscaleTps(histogramQuantile(acc.decodeHist, 0.5, gamma)),
      lowSample: metricN > 0 && metricN < LOW_SAMPLE_THRESHOLD,
      hasTail,
      color: colorByKey.get(acc.key)!,
    };
  });
}

export function sortLatencyRows(
  rows: readonly LatencyRow[],
  column: LatencySortColumn,
  descending: boolean,
): LatencyRow[] {
  const compareOptionalNumber = (a: number | undefined, b: number | undefined) => {
    // Missing values always sink to the bottom regardless of sort direction.
    if (a === undefined && b === undefined) return 0;
    if (a === undefined) return 1;
    if (b === undefined) return -1;
    return descending ? b - a : a - b;
  };
  return [...rows].sort((a, b) => {
    let diff = 0;
    switch (column) {
      case 'model':
        diff =
          a.model.localeCompare(b.model) ||
          (a.disambiguatedProvider ?? '').localeCompare(b.disambiguatedProvider ?? '');
        if (descending) diff = -diff;
        break;
      case 'effort': {
        const ao = a.effort ? (EFFORT_ORDER[a.effort] ?? 50) : 99;
        const bo = b.effort ? (EFFORT_ORDER[b.effort] ?? 50) : 99;
        diff = ao - bo || (a.effort ?? '').localeCompare(b.effort ?? '');
        if (descending) diff = -diff;
        break;
      }
      case 'n':
        diff = descending ? b.metricN - a.metricN : a.metricN - b.metricN;
        if (diff === 0) diff = descending ? b.n - a.n : a.n - b.n;
        break;
      case 'p50':
        diff = compareOptionalNumber(a.p50, b.p50);
        break;
      case 'p90':
        diff = compareOptionalNumber(a.p90, b.p90);
        break;
      case 'p95':
        diff = compareOptionalNumber(a.p95, b.p95);
        break;
      case 'decodeTps':
        diff = compareOptionalNumber(a.decodeTpsP50, b.decodeTpsP50);
        break;
    }
    if (diff !== 0) return diff;
    return b.metricN - a.metricN || b.n - a.n || a.key.localeCompare(b.key);
  });
}

/** Overall median TTFT (ms) across the active window and thread scope for the top KPI tile. */
export function overallMedianTtft(
  series: AnalyticsSeries | undefined,
  scope: Scope,
): number | undefined {
  const latency = series?.latency;
  if (!latency?.summary?.length) return undefined;
  let merged = emptyHistogram();
  for (const cell of latency.summary) {
    if (scope !== 'all' && (scope === 'sub') !== cell.subagent) continue;
    merged = mergeHistograms(merged, cell.ttft);
  }
  return histogramQuantile(merged, 0.5, latency.summaryGamma ?? LATENCY_SUMMARY_GAMMA);
}

export interface LatencyTrendPoint {
  n: number;
  p50?: number;
  p95?: number;
}

export interface LatencyTrendSegment {
  start: number;
  count: number;
  buckets: Int32Array;
  n: Uint32Array;
  p50: Float32Array;
  /** `NaN` when the bucket has fewer than `TAIL_PERCENTILE_MIN_N` samples. */
  p95: Float32Array;
}

export interface LatencyTrendSeries {
  key: string;
  label: string;
  color: string;
  /** Sorted non-overlapping per-page sparse segments (zero per-bucket JS object allocations). */
  segments: LatencyTrendSegment[];
}

/** O(log k) lookup of one bucket's trend point across `series.segments`. */
export function trendPointAt(
  series: LatencyTrendSeries,
  index: number,
): LatencyTrendPoint | undefined {
  for (let s = 0; s < series.segments.length; s++) {
    const seg = series.segments[s];
    const local = index - seg.start;
    if (local < 0 || local >= seg.count) continue;
    const buckets = seg.buckets;
    let lo = 0;
    let hi = buckets.length - 1;
    while (lo <= hi) {
      const mid = (lo + hi) >>> 1;
      const b = buckets[mid];
      if (b === local) {
        const p95 = seg.p95[mid];
        return {
          n: seg.n[mid],
          p50: seg.p50[mid],
          p95: Number.isNaN(p95) ? undefined : p95,
        };
      }
      if (b < local) lo = mid + 1;
      else hi = mid - 1;
    }
    return undefined;
  }
  return undefined;
}

export interface LatencyTrendTrack {
  from: number;
  bucket: number;
  count: number;
  live: number;
  max: number;
  /** True when a single series is highlighted and draws its p50–p95 shaded band. */
  showBand: boolean;
  series: LatencyTrendSeries[];
  /** Ranges where scrolled-back pages have not loaded yet. */
  unread: { start: number; count: number }[];
}

interface CachedGroupTrend {
  key: string;
  model: string;
  effort: string | null;
  provider: string;
  providerName: string;
  metricN: number;
  buckets: Int32Array;
  n: Uint32Array;
  p50: Float32Array;
  p95: Float32Array;
  maxP50: number;
  maxP95: number;
}

interface CachedSeriesTrend {
  groups: Map<string, CachedGroupTrend>;
}

/**
 * Per-`AnalyticsSeries` trend cache mirroring `Analytics.tsx`'s `layersCache`.
 * Immutable historical scrollback pages are aggregated at most once per
 * `(filters, metric)` tuple into compact typed arrays, keeping live refreshes,
 * row pinning, and cold filter/metric switches well inside the 16 ms frame budget
 * even on 30d/15m multi-page histories.
 */
const trendPageCache = new WeakMap<AnalyticsSeries, Map<string, CachedSeriesTrend>>();

/** Precomputed geometric midpoints for common bin indices to avoid repeated `Math.pow` calls. */
const midpointCache = new Map<number, Float64Array>();
function binMidpointFast(bin: number, gamma: number): number {
  if (bin === 0) return 0;
  let table = midpointCache.get(gamma);
  if (!table) {
    table = new Float64Array(1024);
    for (let i = 1; i < table.length; i++) table[i] = gamma ** (i - 0.5);
    midpointCache.set(gamma, table);
  }
  return bin < table.length ? table[bin] : gamma ** (bin - 0.5);
}

/** Zero-allocation quantile extraction from one `LogHistogram` into typed-array output buffers. */
function writeSingleBucketPoint(
  hist: LatencyHistogram,
  gamma: number,
  invScale: number,
  outIndex: number,
  outN: Uint32Array,
  outP50: Float32Array,
  outP95: Float32Array,
): { p50: number; p95: number } {
  const n = hist.count;
  const p50Target = Math.max(1, Math.ceil(0.5 * n));
  const wantP95 = n >= TAIL_PERCENTILE_MIN_N;
  const p95Target = wantP95 ? Math.max(1, Math.ceil(0.95 * n)) : 0;
  const bins = hist.bins ?? [];
  let seen = 0;
  let p50Raw = hist.max;
  let p95Raw = hist.max;
  let gotP50 = false;
  for (let i = 0; i < bins.length; i++) {
    const entry = bins[i];
    seen += entry[1];
    if (!gotP50 && seen >= p50Target) {
      const est = binMidpointFast(entry[0], gamma);
      p50Raw = est < hist.min ? hist.min : est > hist.max ? hist.max : est;
      gotP50 = true;
      if (!wantP95) break;
    }
    if (wantP95 && seen >= p95Target) {
      const est = binMidpointFast(entry[0], gamma);
      p95Raw = est < hist.min ? hist.min : est > hist.max ? hist.max : est;
      break;
    }
  }
  const p50 = p50Raw * invScale;
  const p95 = wantP95 ? p95Raw * invScale : Number.NaN;
  outN[outIndex] = n;
  outP50[outIndex] = p50;
  outP95[outIndex] = p95;
  return { p50, p95 };
}

/** Zero-allocation two-pointer quantile extraction over two `LogHistogram`s (common 2-host case). */
function writeTwoBucketPoint(
  a: LatencyHistogram,
  b: LatencyHistogram,
  gamma: number,
  invScale: number,
  outIndex: number,
  outN: Uint32Array,
  outP50: Float32Array,
  outP95: Float32Array,
): { p50: number; p95: number } {
  const n = a.count + b.count;
  const min = a.min < b.min ? a.min : b.min;
  const max = a.max > b.max ? a.max : b.max;
  const p50Target = Math.max(1, Math.ceil(0.5 * n));
  const wantP95 = n >= TAIL_PERCENTILE_MIN_N;
  const p95Target = wantP95 ? Math.max(1, Math.ceil(0.95 * n)) : 0;
  const left = a.bins ?? [];
  const right = b.bins ?? [];
  let i = 0;
  let j = 0;
  let seen = 0;
  let p50Raw = max;
  let p95Raw = max;
  let gotP50 = false;
  while (i < left.length || j < right.length) {
    let bin: number;
    let count: number;
    if (j >= right.length || (i < left.length && left[i][0] < right[j][0])) {
      bin = left[i][0];
      count = left[i][1];
      i += 1;
    } else if (i >= left.length || right[j][0] < left[i][0]) {
      bin = right[j][0];
      count = right[j][1];
      j += 1;
    } else {
      bin = left[i][0];
      count = left[i][1] + right[j][1];
      i += 1;
      j += 1;
    }
    seen += count;
    if (!gotP50 && seen >= p50Target) {
      const est = binMidpointFast(bin, gamma);
      p50Raw = est < min ? min : est > max ? max : est;
      gotP50 = true;
      if (!wantP95) break;
    }
    if (wantP95 && seen >= p95Target) {
      const est = binMidpointFast(bin, gamma);
      p95Raw = est < min ? min : est > max ? max : est;
      break;
    }
  }
  const p50 = p50Raw * invScale;
  const p95 = wantP95 ? p95Raw * invScale : Number.NaN;
  outN[outIndex] = n;
  outP50[outIndex] = p50;
  outP95[outIndex] = p95;
  return { p50, p95 };
}

/**
 * Computes (or retrieves from `trendPageCache`) the per-`(model, effort, provider)`
 * sparse bucket typed arrays for one `AnalyticsSeries` in a single linear pass over
 * `latency.buckets`, with zero histogram merging allocations for 1- or 2-cell buckets.
 */
function cachedTrendForSeries(
  source: AnalyticsSeries,
  filters: LatencyFilters,
  metric: LatencyMetric,
): CachedSeriesTrend {
  const sig = `${filters.scope}\u0000${filters.host}\u0000${filters.provider}\u0000${filters.route}\u0000${metric}`;
  let byKey = trendPageCache.get(source);
  if (!byKey) {
    byKey = new Map();
    trendPageCache.set(source, byKey);
  }
  const hit = byKey.get(sig);
  if (hit) return hit;

  const groups = new Map<string, CachedGroupTrend>();
  const lat = source.latency;
  if (!lat?.summary?.length || !lat.buckets?.length) {
    const empty: CachedSeriesTrend = { groups };
    byKey.set(sig, empty);
    return empty;
  }

  const gamma = lat.bucketGamma ?? LATENCY_BUCKET_GAMMA;
  const invScale = 1 / metricScale(metric);
  const summary = lat.summary;
  const cellToGroup = new Int32Array(summary.length).fill(-1);
  const groupKeys: string[] = [];
  const groupMeta: {
    key: string;
    model: string;
    effort: string | null;
    provider: string;
    providerName: string;
    metricN: number;
  }[] = [];
  const groupIndexByKey = new Map<string, number>();

  for (let i = 0; i < summary.length; i++) {
    const cell = summary[i];
    if (!cellMatchesFilters(cell, filters)) continue;
    const key = mepKeyOf(cell.model, cell.effort, cell.provider);
    let gIdx = groupIndexByKey.get(key);
    if (gIdx === undefined) {
      gIdx = groupKeys.length;
      groupIndexByKey.set(key, gIdx);
      groupKeys.push(key);
      groupMeta.push({
        key,
        model: cell.model,
        effort: cell.effort ?? null,
        provider: cell.provider,
        providerName: cell.providerName,
        metricN: 0,
      });
    }
    const summaryHist = metricHistogramOf(cell, metric);
    if (summaryHist) groupMeta[gIdx].metricN += summaryHist.count;
    cellToGroup[i] = gIdx;
  }

  const groupCount = groupKeys.length;
  if (groupCount === 0) {
    const empty: CachedSeriesTrend = { groups };
    byKey.set(sig, empty);
    return empty;
  }

  // Single linear pass over `lat.buckets` with zero-allocation slots for 1st & 2nd cell
  // hitting each `(group, bucket)` (covers single-host and Mac+VM 2-host buckets with zero clones).
  const bucketCount = source.count;
  const perGroupFirst: (LatencyHistogram | undefined)[][] = Array.from(
    { length: groupCount },
    () => new Array<LatencyHistogram | undefined>(bucketCount),
  );
  const perGroupSecond: (LatencyHistogram | undefined)[][] = Array.from(
    { length: groupCount },
    () => new Array<LatencyHistogram | undefined>(bucketCount),
  );
  const perGroupOverflow: (Map<number, LatencyHistogram> | undefined)[] = new Array<
    Map<number, LatencyHistogram> | undefined
  >(groupCount);
  const perGroupTouched: number[][] = Array.from({ length: groupCount }, () => []);
  const perGroupSorted = new Uint8Array(groupCount).fill(1);
  const perGroupLastBucket = new Int32Array(groupCount).fill(-1);

  const buckets = lat.buckets;
  for (let i = 0; i < buckets.length; i++) {
    const entry = buckets[i];
    const gIdx = cellToGroup[entry.cell];
    if (gIdx < 0 || entry.bucket < 0 || entry.bucket >= bucketCount) continue;
    const hist = metricHistogramOf(entry, metric);
    if (!hist || hist.count === 0) continue;
    const b = entry.bucket;
    const first = perGroupFirst[gIdx][b];
    if (first === undefined) {
      perGroupFirst[gIdx][b] = hist;
      perGroupTouched[gIdx].push(b);
      if (b < perGroupLastBucket[gIdx]) perGroupSorted[gIdx] = 0;
      perGroupLastBucket[gIdx] = b;
    } else {
      const second = perGroupSecond[gIdx][b];
      if (second === undefined) {
        perGroupSecond[gIdx][b] = hist;
      } else {
        let overflow = perGroupOverflow[gIdx];
        if (!overflow) {
          overflow = new Map();
          perGroupOverflow[gIdx] = overflow;
        }
        const cur = overflow.get(b) ?? mergeHistograms(first, second);
        overflow.set(b, mergeHistograms(cur, hist));
      }
    }
  }

  for (let gIdx = 0; gIdx < groupCount; gIdx++) {
    const touched = perGroupTouched[gIdx];
    const len = touched.length;
    if (len === 0) continue;
    if (perGroupSorted[gIdx] === 0) touched.sort((a, b) => a - b);
    const firstArr = perGroupFirst[gIdx];
    const secondArr = perGroupSecond[gIdx];
    const overflow = perGroupOverflow[gIdx];
    const outBuckets = new Int32Array(len);
    const outN = new Uint32Array(len);
    const outP50 = new Float32Array(len);
    const outP95 = new Float32Array(len);
    let maxP50 = 0;
    let maxP95 = 0;
    let bucketTotalN = 0;

    for (let t = 0; t < len; t++) {
      const b = touched[t];
      outBuckets[t] = b;
      const ov = overflow?.get(b);
      let res: { p50: number; p95: number };
      if (ov !== undefined) {
        res = writeSingleBucketPoint(ov, gamma, invScale, t, outN, outP50, outP95);
      } else {
        const second = secondArr[b];
        if (second === undefined) {
          res = writeSingleBucketPoint(firstArr[b]!, gamma, invScale, t, outN, outP50, outP95);
        } else {
          res = writeTwoBucketPoint(firstArr[b]!, second, gamma, invScale, t, outN, outP50, outP95);
        }
      }
      bucketTotalN += outN[t];
      if (res.p50 > maxP50) maxP50 = res.p50;
      if (!Number.isNaN(res.p95) && res.p95 > maxP95) maxP95 = res.p95;
    }

    const meta = groupMeta[gIdx];
    groups.set(meta.key, {
      key: meta.key,
      model: meta.model,
      effort: meta.effort,
      provider: meta.provider,
      providerName: meta.providerName,
      metricN: Math.max(meta.metricN, bucketTotalN),
      buckets: outBuckets,
      n: outN,
      p50: outP50,
      p95: outP95,
      maxP50,
      maxP95,
    });
  }

  const result: CachedSeriesTrend = { groups };
  byKey.set(sig, result);
  return result;
}

/**
 * Builds the synchronized scrollable latency trend track across scrolled-back
 * `pages` and the live `series`, matching `analyticsSeries::track`'s bucket
 * coordinate space so scrolling stays locked with Sampling, Tokens, and Web Searches.
 *
 * Includes models present only in loaded scrollback history (not just `live`),
 * and caches immutable page aggregates in `trendPageCache` so interactions stay
 * well under the 16 ms responsiveness budget.
 */
export function buildLatencyTrend(
  pages: readonly Page[],
  live: AnalyticsSeries,
  rows: readonly LatencyRow[],
  pinnedKey: string | null,
  filters: LatencyFilters,
  metric: LatencyMetric,
): LatencyTrendTrack {
  const from = pages[0]?.from ?? Date.parse(live.from);
  const unread: { start: number; count: number }[] = [];
  const segments: { start: number; count: number; cached?: CachedSeriesTrend }[] = [];
  let cursor = 0;
  for (const page of pages) {
    if (!page.series) unread.push({ start: cursor, count: page.count });
    segments.push({
      start: cursor,
      count: page.count,
      cached: page.series ? cachedTrendForSeries(page.series, filters, metric) : undefined,
    });
    cursor += page.count;
  }
  segments.push({
    start: cursor,
    count: live.count,
    cached: cachedTrendForSeries(live, filters, metric),
  });
  const totalCount = cursor + live.count;

  // Gather candidate `(model, effort, provider)` groups across BOTH live and loaded scrollback pages.
  interface Candidate {
    key: string;
    model: string;
    effort: string | null;
    provider: string;
    providerName: string;
    totalMetricN: number;
    liveColor?: string;
  }
  const candidates = new Map<string, Candidate>();
  const liveColorByKey = new Map<string, string>();
  for (const row of rows) liveColorByKey.set(row.key, row.color);

  const providersPerModelEffort = new Map<string, Set<string>>();
  for (const seg of segments) {
    if (!seg.cached) continue;
    for (const group of seg.cached.groups.values()) {
      const meKey = `${group.model}\u0000${group.effort ?? ''}`;
      let set = providersPerModelEffort.get(meKey);
      if (!set) {
        set = new Set();
        providersPerModelEffort.set(meKey, set);
      }
      set.add(group.provider);
      const existing = candidates.get(group.key);
      if (existing) {
        existing.totalMetricN += group.metricN;
      } else {
        candidates.set(group.key, {
          key: group.key,
          model: group.model,
          effort: group.effort,
          provider: group.provider,
          providerName: group.providerName,
          totalMetricN: group.metricN,
          liveColor: liveColorByKey.get(group.key),
        });
      }
    }
  }

  const pinnedCandidate = pinnedKey ? candidates.get(pinnedKey) : undefined;
  const chosen = pinnedCandidate
    ? [pinnedCandidate]
    : [...candidates.values()]
        .sort((a, b) => b.totalMetricN - a.totalMetricN || a.key.localeCompare(b.key))
        .slice(0, MAX_TREND_SERIES);

  const showBand = chosen.length === 1;
  let max = 0;
  let nextExtraColor = rows.length;

  const trendSeries: LatencyTrendSeries[] = chosen.map((cand) => {
    const meKey = `${cand.model}\u0000${cand.effort ?? ''}`;
    const disambiguate = (providersPerModelEffort.get(meKey)?.size ?? 0) > 1;
    const label = [cand.model, cand.effort ?? null, disambiguate ? `(${cand.providerName})` : null]
      .filter(Boolean)
      .join(' · ');
    const color = cand.liveColor ?? seriesColor(nextExtraColor++);
    const outSegments: LatencyTrendSegment[] = [];

    for (const seg of segments) {
      const group = seg.cached?.groups.get(cand.key);
      if (!group) continue;
      if (group.maxP50 > max) max = group.maxP50;
      if (showBand && group.maxP95 > max) max = group.maxP95;
      outSegments.push({
        start: seg.start,
        count: seg.count,
        buckets: group.buckets,
        n: group.n,
        p50: group.p50,
        p95: group.p95,
      });
    }

    return { key: cand.key, label, color, segments: outSegments };
  });

  return {
    from,
    bucket: live.bucket,
    count: totalCount,
    live: live.count,
    max,
    showBand,
    series: trendSeries,
    unread,
  };
}

export function formatDurationMs(ms: number | undefined): string {
  if (ms === undefined || !Number.isFinite(ms)) return '–';
  if (ms < 1_000) return `${Math.round(ms)} ms`;
  if (ms < 10_000) return `${(ms / 1_000).toFixed(2).replace(/\.?0+$/, '')}s`;
  if (ms < 60_000) return `${(ms / 1_000).toFixed(1).replace(/\.0$/, '')}s`;
  const minutes = Math.floor(ms / 60_000);
  const seconds = Math.round((ms % 60_000) / 1_000);
  return seconds === 60
    ? `${minutes + 1}m`
    : seconds > 0
      ? `${minutes}m ${seconds}s`
      : `${minutes}m`;
}

export function formatDecodeTps(tps: number | undefined): string {
  if (tps === undefined || !Number.isFinite(tps)) return '–';
  if (tps >= 100) return `${Math.round(tps)}/s`;
  return `${tps.toFixed(1).replace(/\.0$/, '')}/s`;
}

export function formatMetricValue(value: number | undefined, metric: LatencyMetric): string {
  return metric === 'decodeTps' ? formatDecodeTps(value) : formatDurationMs(value);
}

export function formatEffort(effort: string | null | undefined): string {
  return effort || '—';
}

export function formatRoute(route: LatencyRouteKind): string {
  switch (route) {
    case 'gateway':
      return 'Gateway';
    case 'direct':
      return 'Direct';
    case 'local':
      return 'Local';
  }
}
