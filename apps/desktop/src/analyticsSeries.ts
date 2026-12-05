import type { AnalyticsGroup, AnalyticsSeries, Warp } from './types';
import { joinLatency } from './analyticsLatency';

export const WINDOWS = [
  { id: '6h', label: '6h', ms: 6 * 3_600_000 },
  { id: '24h', label: '24h', ms: 24 * 3_600_000 },
  { id: '7d', label: '7d', ms: 7 * 86_400_000 },
  { id: '30d', label: '30d', ms: 30 * 86_400_000 },
] as const;
export type WindowId = (typeof WINDOWS)[number]['id'];

export const BUCKETS = [
  { seconds: 300, label: '5m' },
  { seconds: 900, label: '15m' },
  { seconds: 3_600, label: '1h' },
  { seconds: 86_400, label: '1d' },
] as const;
export type BucketSeconds = (typeof BUCKETS)[number]['seconds'];

/** The daemon's cap on buckets per answer (`analytics::MAX_BUCKETS`). */
export const MAX_BUCKETS = 3_000;

export type Scope = 'all' | 'top' | 'sub';
export type TokenView = 'type' | 'warp';
export type TokenKind = 'input' | 'cachedInput' | 'cacheWrite' | 'output';

export const TOKEN_KINDS: { kind: TokenKind; label: string; color: string }[] = [
  { kind: 'input', label: 'Input', color: 'var(--warp-0)' },
  { kind: 'cachedInput', label: 'Cached input', color: 'var(--warp-1)' },
  { kind: 'cacheWrite', label: 'Cache write', color: 'var(--warp-2)' },
  { kind: 'output', label: 'Output', color: 'var(--warp-4)' },
];

export const NO_WARP_COLOR = 'var(--analytics-neutral)';

/** Local midnight of the day holding `at`. */
export function localMidnight(at: number) {
  const day = new Date(at);
  day.setHours(0, 0, 0, 0);
  return day.getTime();
}

/** Local midnight `days` calendar days after the midnight `midnight`; a day may last 23 or 25 hours. */
function addDays(midnight: number, days: number) {
  const day = new Date(midnight);
  day.setDate(day.getDate() + days);
  return day.getTime();
}

/** When bucket `index` starts: day buckets start at local midnights, others every `bucket` seconds. */
export function bucketStart(from: number, bucket: number, index: number) {
  return bucket === 86_400 ? addDays(from, index) : from + index * bucket * 1_000;
}

/** Whether a window divides into at least two and at most `MAX_BUCKETS` buckets of this size. */
export function bucketFits(window: WindowId, bucket: BucketSeconds) {
  const ms = WINDOWS.find((entry) => entry.id === window)!.ms;
  const count = ms / (bucket * 1_000);
  return count >= 2 && count <= MAX_BUCKETS;
}

/**
 * The query for a window ending `now`: the first bucket starts on a bucket
 * edge (local midnight for day buckets), so buckets stay put as time rolls.
 */
export function analyticsQuery(window: WindowId, bucket: BucketSeconds, now: number) {
  const span = WINDOWS.find((entry) => entry.id === window)!.ms;
  const size = bucket * 1_000;
  const start = now - span;
  if (bucket === 86_400) {
    // Local days: the daemon takes each start, since a day across a clock
    // change is not 24 hours long.
    // The first midnight inside the window, or today's for a window shorter than a day.
    const from = Math.min(addDays(localMidnight(start), 1), localMidnight(now));
    const starts: string[] = [];
    for (let day = from; day < now; day = addDays(day, 1)) starts.push(new Date(day).toISOString());
    return {
      from: starts[0],
      to: new Date(now).toISOString(),
      bucket,
      today: new Date(localMidnight(now)).toISOString(),
      starts,
    };
  }
  const from = Math.floor(start / size) * size + size;
  return {
    from: new Date(from).toISOString(),
    to: new Date(now).toISOString(),
    bucket,
    today: new Date(localMidnight(now)).toISOString(),
  };
}

/**
 * The query for the buckets from `from` to before `to`, both bucket edges:
 * local midnights for day buckets, which the daemon takes one by one.
 */
export function rangeQuery(bucket: BucketSeconds, from: number, to: number, now: number) {
  const today = new Date(localMidnight(now)).toISOString();
  if (bucket === 86_400) {
    const starts: string[] = [];
    for (let day = from; day < to; day = addDays(day, 1)) starts.push(new Date(day).toISOString());
    return { from: starts[0], to: new Date(to).toISOString(), bucket, today, starts };
  }
  return { from: new Date(from).toISOString(), to: new Date(to).toISOString(), bucket, today };
}

/** Where the page of `window` that ends at the bucket edge `from` starts. */
export function pageStart(window: WindowId, bucket: BucketSeconds, from: number) {
  const span = WINDOWS.find((entry) => entry.id === window)!.ms;
  return bucket === 86_400 ? addDays(from, -Math.round(span / 86_400_000)) : from - span;
}

/**
 * The bucket edge at most `limit` buckets after the edge `from`, and no
 * later than `to`: one read's worth of a longer range.
 */
export function readEnd(bucket: BucketSeconds, from: number, to: number, limit = MAX_BUCKETS) {
  return Math.min(to, bucket === 86_400 ? addDays(from, limit) : from + limit * bucket * 1_000);
}

/** The buckets a page of `window` holds, which no read exceeds. */
export function pageBuckets(window: WindowId, bucket: BucketSeconds) {
  return Math.round(WINDOWS.find((entry) => entry.id === window)!.ms / (bucket * 1_000));
}

/**
 * One series of `older`'s buckets followed by `newer`'s, which start where
 * `older`'s end. Everything that is not per bucket (today, in flight, the
 * hosts, the web search summary) is `newer`'s.
 */
export function joinSeries(older: AnalyticsSeries, newer: AnalyticsSeries): AnalyticsSeries {
  const key = (group: AnalyticsGroup) => `${group.warp ?? ''}\u0000${group.subagent}`;
  const groups = new Map<string, [AnalyticsGroup | undefined, AnalyticsGroup | undefined]>();
  for (const group of older.groups) groups.set(key(group), [group, undefined]);
  for (const group of newer.groups) groups.set(key(group), [groups.get(key(group))?.[0], group]);
  const zeros = (count: number) => new Array<number>(count).fill(0);
  const field = (
    pair: [AnalyticsGroup | undefined, AnalyticsGroup | undefined],
    name: 'sampling' | 'input' | 'cachedInput' | 'cacheWrite' | 'output' | 'searches',
  ) => (pair[0]?.[name] ?? zeros(older.count)).concat(pair[1]?.[name] ?? zeros(newer.count));
  return {
    ...newer,
    from: older.from,
    count: older.count + newer.count,
    groups: [...groups.values()].map((pair) => ({
      warp: (pair[0] ?? pair[1])!.warp,
      subagent: (pair[0] ?? pair[1])!.subagent,
      sampling: field(pair, 'sampling'),
      input: field(pair, 'input'),
      cachedInput: field(pair, 'cachedInput'),
      cacheWrite: field(pair, 'cacheWrite'),
      output: field(pair, 'output'),
      searches: field(pair, 'searches'),
    })),
    peaks: {
      all: older.peaks.all.concat(newer.peaks.all),
      topLevel: older.peaks.topLevel.concat(newer.peaks.topLevel),
      subagent: older.peaks.subagent.concat(newer.peaks.subagent),
    },
    peaksSummed: older.peaksSummed || newer.peaksSummed,
    latency: joinLatency(older.latency, older.count, newer.latency),
  };
}

/** When the next bucket starts after `now`, to roll the window. */
export function nextEdge(bucket: BucketSeconds, now: number) {
  if (bucket === 86_400) return addDays(localMidnight(now), 1);
  const size = bucket * 1_000;
  return Math.floor(now / size) * size + size;
}

export interface Layer {
  key: string;
  label: string;
  color: string;
  values: number[];
}

const inScope = (group: AnalyticsGroup, scope: Scope) =>
  scope === 'all' || (scope === 'sub') === group.subagent;

/**
 * Per-warp layers of one per-bucket field, in sidebar warp order, with
 * threads outside any warp (or in a warp this window no longer knows) last.
 */
export function warpLayers(
  series: AnalyticsSeries,
  warps: readonly Warp[],
  scope: Scope,
  field: (group: AnalyticsGroup) => number[],
  colorOf: (warp: Warp) => string,
): Layer[] {
  const byWarp = new Map<string | null, number[]>();
  for (const group of series.groups) {
    if (!inScope(group, scope)) continue;
    const key = group.warp && warps.some((warp) => warp.id === group.warp) ? group.warp : null;
    const values = byWarp.get(key) ?? new Array<number>(series.count).fill(0);
    field(group).forEach((value, index) => (values[index] += value));
    byWarp.set(key, values);
  }
  const layers: Layer[] = [];
  for (const warp of warps) {
    const values = byWarp.get(warp.id);
    if (values?.some((value) => value > 0))
      layers.push({ key: warp.id, label: warp.name, color: colorOf(warp), values });
  }
  const loose = byWarp.get(null);
  if (loose?.some((value) => value > 0))
    layers.push({ key: 'none', label: 'No warp', color: NO_WARP_COLOR, values: loose });
  return layers;
}

/** Token layers by kind: input, cached input, cache write, output. */
export function tokenLayers(series: AnalyticsSeries, scope: Scope): Layer[] {
  return TOKEN_KINDS.map(({ kind, label, color }) => {
    const values = new Array<number>(series.count).fill(0);
    for (const group of series.groups)
      if (inScope(group, scope)) group[kind].forEach((value, index) => (values[index] += value));
    return { key: kind, label, color, values };
  }).filter((layer) => layer.values.some((value) => value > 0));
}

export const groupTokens = (group: AnalyticsGroup) =>
  group.input.map(
    (value, index) =>
      value + group.cachedInput[index] + group.cacheWrite[index] + group.output[index],
  );

export function peaksOf(series: AnalyticsSeries, scope: Scope) {
  return scope === 'all'
    ? series.peaks.all
    : scope === 'top'
      ? series.peaks.topLevel
      : series.peaks.subagent;
}

export function todayOf(series: AnalyticsSeries, scope: Scope) {
  const { topLevel, subagent } = series.today;
  if (scope === 'top') return topLevel;
  if (scope === 'sub') return subagent;
  return {
    tokens: topLevel.tokens + subagent.tokens,
    seconds: topLevel.seconds + subagent.seconds,
  };
}

export const groupSearches = (group: AnalyticsGroup) => group.searches ?? [];

/** Web searches sent since local midnight in `scope`, if the series has them. */
export function searchesTodayOf(series: AnalyticsSeries, scope: Scope) {
  if (!series.webSearch) return undefined;
  const { topLevel, subagent } = series.webSearch.today;
  return scope === 'top' ? topLevel : scope === 'sub' ? subagent : topLevel + subagent;
}

/** The threads in `scope` with the most searches in the window, most first. */
export function searchThreadsOf(series: AnalyticsSeries, scope: Scope, limit = 20) {
  return (series.webSearch?.threads ?? [])
    .filter((row) => scope === 'all' || (scope === 'sub') === row.subagent)
    .slice(0, limit);
}

export function inFlightOf(series: AnalyticsSeries, scope: Scope) {
  const { topLevel, subagent } = series.inFlight;
  return scope === 'top' ? topLevel : scope === 'sub' ? subagent : topLevel + subagent;
}

export function formatTokens(value: number) {
  for (const [unit, size] of [
    ['B', 1e9],
    ['M', 1e6],
    ['k', 1e3],
  ] as const)
    if (value >= size) {
      const scaled = value / size;
      return `${scaled.toFixed(scaled < 10 ? 2 : scaled < 100 ? 1 : 0)}${unit}`;
    }
  return String(Math.round(value));
}

export function formatHours(seconds: number) {
  const hours = seconds / 3_600;
  return hours < 10 ? `${hours.toFixed(1)}h` : `${Math.round(hours)}h`;
}

/** A round upper bound for a chart's y axis. */
export function niceMax(value: number) {
  if (value <= 0) return 1;
  const magnitude = 10 ** Math.floor(Math.log10(value));
  for (const step of [1, 2, 2.5, 5, 10]) if (value <= step * magnitude) return step * magnitude;
  return 10 * magnitude;
}

/** How many buckets lie from the bucket edge `from` to the edge `to`. */
export function bucketCount(bucket: BucketSeconds, from: number, to: number) {
  if (bucket !== 86_400) return Math.round((to - from) / (bucket * 1_000));
  let count = 0;
  for (let day = from; day < to; day = addDays(day, 1)) count += 1;
  return count;
}

/**
 * A run of buckets before the live window. Its data is read when the view
 * comes near and let go when the view moves far, so the page holds a few
 * views' worth however far back the reader scrolled.
 */
export interface Page {
  from: number;
  to: number;
  count: number;
  series?: AnalyticsSeries;
  /** The history token (`AnalyticsSeries.history`) `series` was read under. */
  token?: string;
  /** Reads of it that failed in a row, and when the last did. */
  failed?: { times: number; at: number };
}

/** How long after `times` failed reads in a row the next one waits: 2 s, doubling, a minute at most. */
export function retryAfter(times: number) {
  return Math.min(60_000, 2_000 * 2 ** Math.max(0, times - 1));
}

/**
 * `pages` reaching to `liveFrom`, where the live window starts once it
 * rolled on: an unread newest page grows, a read one gets pages after it,
 * each at most `limit` buckets.
 */
export function toLive(
  pages: Page[],
  bucket: BucketSeconds,
  liveFrom: number,
  limit: number,
): Page[] {
  const last = pages.at(-1);
  if (!last || last.to >= liveFrom) return pages;
  const kept = last.series ? pages : pages.slice(0, -1);
  const added: Page[] = [];
  for (let from = last.series ? last.to : last.from; from < liveFrom;) {
    const to = readEnd(bucket, from, liveFrom, limit);
    added.push({ from, to, count: bucketCount(bucket, from, to) });
    from = to;
  }
  return [...kept, ...added];
}

/** `pages` with an unread page of `window` before the oldest bucket, which starts at `oldest`. */
export function withEarlier(
  pages: Page[],
  window: WindowId,
  bucket: BucketSeconds,
  oldest: number,
): Page[] {
  const from = pageStart(window, bucket, oldest);
  return [{ from, to: oldest, count: bucketCount(bucket, from, oldest) }, ...pages];
}

/** `pages` with the data of those outside `from`–`to` let go. */
export function evict(pages: Page[], from: number, to: number): Page[] {
  return pages.some((page) => page.series && (page.to <= from || page.from >= to))
    ? pages.map((page) =>
        page.series && (page.to <= from || page.from >= to)
          ? { from: page.from, to: page.to, count: page.count }
          : page,
      )
    : pages;
}

/**
 * `pages` with each read page joined to the read one before it while they
 * hold at most `limit` buckets together and were read under one token,
 * neither waiting to be read again:
 * the pages the live window rolls past, a bucket or two each, become one.
 */
export function mergeRead(pages: Page[], limit: number): Page[] {
  const merged: Page[] = [];
  for (const page of pages) {
    const last = merged.at(-1);
    if (
      last?.series &&
      page.series &&
      !last.failed &&
      !page.failed &&
      last.token === page.token &&
      last.count + page.count <= limit
    )
      merged[merged.length - 1] = {
        from: last.from,
        to: page.to,
        count: last.count + page.count,
        series: joinSeries(last.series, page.series),
        token: last.token,
      };
    else merged.push(page);
  }
  return merged.length === pages.length ? pages : merged;
}

/** One chart's layer values over a run of its buckets; none while unread. */
export interface Part {
  /** The index of its first bucket in the chart. */
  start: number;
  count: number;
  layers?: Layer[];
  line?: number[];
  /** Its highest stack or line value. */
  max?: number;
}

/** A chart's buckets: the earlier pages' parts, then the live window's. */
export interface Track {
  from: number;
  bucket: number;
  count: number;
  /** The live window's buckets, which set the chart's scale. */
  live: number;
  parts: Part[];
  /** Every layer any part has, in `order`. */
  layers: Omit<Layer, 'values'>[];
  max: number;
}

/** The highest stacked total or line value of `layers` and `line`. */
export function partMax(layers: Layer[], line?: number[]) {
  let max = 0;
  const count = Math.max(0, ...layers.map((layer) => layer.values.length), line?.length ?? 0);
  for (let index = 0; index < count; index++) {
    let sum = 0;
    for (const layer of layers) sum += layer.values[index] ?? 0;
    max = Math.max(max, sum, line?.[index] ?? 0);
  }
  return max;
}

/** A track of `parts`, which follow one another from `from`, with their layers in `order`. */
export function track(
  from: number,
  bucket: number,
  live: number,
  parts: Part[],
  order: string[],
): Track {
  const known = new Map<string, Omit<Layer, 'values'>>();
  for (const part of parts)
    for (const layer of part.layers ?? [])
      if (!known.has(layer.key))
        known.set(layer.key, { key: layer.key, label: layer.label, color: layer.color });
  const last = parts.at(-1);
  return {
    from,
    bucket,
    count: last ? last.start + last.count : 0,
    live,
    parts,
    layers: order.flatMap((key) => known.get(key) ?? []),
    max: parts.reduce((max, part) => Math.max(max, part.max ?? 0), 0),
  };
}
