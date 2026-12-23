import { describe, expect, it } from 'vitest';
import {
  buildLatencyRows,
  buildLatencyTrend,
  DECODE_TPS_SCALE,
  formatDecodeTps,
  formatDurationMs,
  histogramMean,
  histogramQuantile,
  joinLatency,
  LATENCY_BUCKET_GAMMA,
  LATENCY_SUMMARY_GAMMA,
  latencyFilterOptions,
  LOW_SAMPLE_THRESHOLD,
  mergeHistograms,
  overallMedianTtft,
  sortLatencyRows,
  trendPointAt,
} from '../src/analyticsLatency';
import { joinSeries } from '../src/analyticsSeries';
import type {
  AnalyticsLatency,
  AnalyticsSeries,
  LatencyCell,
  LatencyHistogram,
} from '../src/types';

function buildHistogram(values: number[], gamma: number): LatencyHistogram {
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
  const bins = [...counts.entries()].sort((a, b) => a[0] - b[0]);
  return values.length === 0
    ? { count: 0, min: 0, max: 0, sum: 0, bins: [] }
    : { count: values.length, min, max, sum, bins };
}

function makeCell(overrides: Partial<LatencyCell> = {}): LatencyCell {
  return {
    host: 'mac',
    provider: 'anthropic',
    providerName: 'Anthropic',
    route: 'direct',
    model: 'claude-opus-4-6',
    effort: 'high',
    subagent: false,
    n: 12,
    retried: 0,
    ttft: buildHistogram(
      [400, 450, 500, 520, 540, 560, 600, 650, 700, 800, 900, 1100],
      LATENCY_SUMMARY_GAMMA,
    ),
    firstVisible: buildHistogram(
      [900, 1000, 1100, 1150, 1200, 1250, 1300, 1400, 1500, 1700, 1900, 2200],
      LATENCY_SUMMARY_GAMMA,
    ),
    total: buildHistogram(
      [2000, 2200, 2400, 2600, 2800, 3000, 3200, 3500, 3800, 4200, 4800, 5500],
      LATENCY_SUMMARY_GAMMA,
    ),
    decodeTps: buildHistogram(
      [480, 500, 520, 530, 540, 550, 560, 570, 580, 600, 620, 650],
      LATENCY_SUMMARY_GAMMA,
    ),
    ...overrides,
  };
}

function emptySeries(
  from: string,
  to: string,
  count: number,
  latency?: AnalyticsLatency,
): AnalyticsSeries {
  return {
    from,
    to,
    bucket: 900,
    count,
    groups: [],
    peaks: {
      all: Array(count).fill(0),
      topLevel: Array(count).fill(0),
      subagent: Array(count).fill(0),
    },
    today: { topLevel: { tokens: 0, seconds: 0 }, subagent: { tokens: 0, seconds: 0 } },
    inFlight: { topLevel: 0, subagent: 0 },
    latency,
  };
}

describe('LogHistogram TS parity with Rust', () => {
  it('computes accurate quantiles within 1% (summary) and 2.5% (bucket) and merges associatively', () => {
    const raw: number[] = [];
    for (let i = 0; i < 600; i++) {
      raw.push(i % 10 < 7 ? 200 + ((i * 23) % 1500) : 2000 + ((i * 197) % 25000));
    }
    const sorted = [...raw].sort((a, b) => a - b);
    const exact = (p: number) => sorted[Math.max(1, Math.ceil(p * sorted.length)) - 1];

    for (const [gamma, bound] of [
      [LATENCY_SUMMARY_GAMMA, 0.011],
      [LATENCY_BUCKET_GAMMA, 0.026],
    ] as const) {
      const whole = buildHistogram(raw, gamma);
      for (const p of [0.5, 0.9, 0.95]) {
        const est = histogramQuantile(whole, p, gamma)!;
        const truth = exact(p);
        expect(Math.abs(est - truth) / truth).toBeLessThanOrEqual(bound);
      }
      // Split across two hosts and verify exact associative merge.
      const hostA = buildHistogram(
        raw.filter((_, i) => i % 2 === 0),
        gamma,
      );
      const hostB = buildHistogram(
        raw.filter((_, i) => i % 2 === 1),
        gamma,
      );
      expect(mergeHistograms(hostA, hostB)).toEqual(whole);
      expect(mergeHistograms(hostB, hostA)).toEqual(whole);
    }

    // Single sample and zero sample return exact values.
    const single = buildHistogram([1234], LATENCY_SUMMARY_GAMMA);
    expect(histogramQuantile(single, 0.5, LATENCY_SUMMARY_GAMMA)).toBe(1234);
    expect(histogramQuantile(single, 0.95, LATENCY_SUMMARY_GAMMA)).toBe(1234);
    expect(histogramMean(single)).toBe(1234);
    expect(
      histogramQuantile(buildHistogram([0], LATENCY_SUMMARY_GAMMA), 0.5, LATENCY_SUMMARY_GAMMA),
    ).toBe(0);
    expect(histogramQuantile(undefined, 0.5, LATENCY_SUMMARY_GAMMA)).toBeUndefined();
  });
});

describe('buildLatencyRows & filtering (Q1-Q4 Option A)', () => {
  it('auto-splits (model, effort) by provider when > 1 provider served it, and merges single-provider rows', () => {
    const latency: AnalyticsLatency = {
      summaryGamma: LATENCY_SUMMARY_GAMMA,
      bucketGamma: LATENCY_BUCKET_GAMMA,
      summary: [
        // Same (model, effort) on two providers (Gateway vs Direct) -> must split!
        makeCell({
          host: 'mac',
          provider: 'hosted',
          providerName: 'Hosted Gateway',
          route: 'gateway',
          n: 10,
          retried: 2,
        }),
        makeCell({
          host: 'vm',
          provider: 'hosted',
          providerName: 'Hosted Gateway',
          route: 'gateway',
          n: 5,
          retried: 1,
        }),
        makeCell({
          host: 'mac',
          provider: 'anthropic',
          providerName: 'Anthropic',
          route: 'direct',
          n: 12,
        }),
        // Single-provider model across two hosts -> collapses to one plain row!
        makeCell({
          host: 'mac',
          provider: 'openai',
          providerName: 'OpenAI',
          route: 'direct',
          model: 'gpt-5.4',
          effort: 'medium',
          n: 10,
          ttft: buildHistogram(
            [300, 320, 340, 360, 380, 400, 420, 440, 460, 480],
            LATENCY_SUMMARY_GAMMA,
          ),
        }),
        makeCell({
          host: 'vm',
          provider: 'openai',
          providerName: 'OpenAI',
          route: 'direct',
          model: 'gpt-5.4',
          effort: 'medium',
          n: 4,
          ttft: buildHistogram([500, 520, 540, 560], LATENCY_SUMMARY_GAMMA),
        }),
      ],
    };

    const rows = buildLatencyRows(
      latency,
      { scope: 'all', host: 'all', provider: 'all', route: 'all' },
      'ttft',
    );
    expect(rows).toHaveLength(3);
    const opusGw = rows.find(
      (r) => r.model === 'claude-opus-4-6' && r.disambiguatedProvider === 'Hosted Gateway',
    );
    const opusDirect = rows.find(
      (r) => r.model === 'claude-opus-4-6' && r.disambiguatedProvider === 'Anthropic',
    );
    const gpt = rows.find((r) => r.model === 'gpt-5.4');
    expect(opusGw).toBeDefined();
    expect(opusGw!.n).toBe(15);
    expect(opusGw!.retried).toBe(3);
    expect(opusDirect).toBeDefined();
    expect(opusDirect!.n).toBe(12);
    expect(gpt).toBeDefined();
    expect(gpt!.disambiguatedProvider).toBeNull();
    expect(gpt!.n).toBe(14);
    expect(gpt!.metricN).toBe(14);

    // Filtering by route='direct' leaves only one provider for claude-opus-4-6 -> no split needed!
    const directOnly = buildLatencyRows(
      latency,
      { scope: 'all', host: 'all', provider: 'all', route: 'direct' },
      'ttft',
    );
    const opusFiltered = directOnly.find((r) => r.model === 'claude-opus-4-6')!;
    expect(opusFiltered.disambiguatedProvider).toBeNull();
  });

  it('flags low-sample rows (n < 10), hides tail percentiles for n < 3, and unscales decode tok/s', () => {
    const latency: AnalyticsLatency = {
      summaryGamma: LATENCY_SUMMARY_GAMMA,
      bucketGamma: LATENCY_BUCKET_GAMMA,
      summary: [
        makeCell({
          model: 'tiny-2',
          effort: undefined,
          n: 2,
          ttft: buildHistogram([250, 350], LATENCY_SUMMARY_GAMMA),
          decodeTps: buildHistogram(
            [80 * DECODE_TPS_SCALE, 90 * DECODE_TPS_SCALE],
            LATENCY_SUMMARY_GAMMA,
          ),
        }),
        makeCell({
          model: 'small-6',
          effort: 'low',
          n: 6,
          ttft: buildHistogram([200, 220, 240, 260, 280, 300], LATENCY_SUMMARY_GAMMA),
        }),
      ],
    };

    const ttftRows = buildLatencyRows(
      latency,
      { scope: 'all', host: 'all', provider: 'all', route: 'all' },
      'ttft',
    );
    const tiny = ttftRows.find((r) => r.model === 'tiny-2')!;
    expect(tiny.effort).toBeNull();
    expect(tiny.lowSample).toBe(true);
    expect(tiny.hasTail).toBe(false);
    expect(tiny.p50).toBeDefined();
    expect(tiny.p90).toBeUndefined();
    expect(tiny.p95).toBeUndefined();
    expect(tiny.decodeTpsP50).toBeCloseTo(80, 0);

    const small = ttftRows.find((r) => r.model === 'small-6')!;
    expect(small.metricN).toBeLessThan(LOW_SAMPLE_THRESHOLD);
    expect(small.lowSample).toBe(true);
    expect(small.hasTail).toBe(true);
    expect(small.p90).toBeDefined();
    expect(small.p95).toBeDefined();
  });

  it('sorts rows cleanly with missing metrics always placed last', () => {
    const latency: AnalyticsLatency = {
      summaryGamma: LATENCY_SUMMARY_GAMMA,
      bucketGamma: LATENCY_BUCKET_GAMMA,
      summary: [
        makeCell({
          model: 'slow',
          effort: 'high',
          ttft: buildHistogram([1500, 1600, 1700], LATENCY_SUMMARY_GAMMA),
          firstVisible: undefined,
        }),
        makeCell({
          model: 'fast',
          effort: 'low',
          ttft: buildHistogram([300, 320, 340], LATENCY_SUMMARY_GAMMA),
          firstVisible: buildHistogram([400, 420, 440], LATENCY_SUMMARY_GAMMA),
        }),
      ],
    };
    const rows = buildLatencyRows(
      latency,
      { scope: 'all', host: 'all', provider: 'all', route: 'all' },
      'firstVisible',
    );
    expect(sortLatencyRows(rows, 'p50', false).map((r) => r.model)).toEqual(['fast', 'slow']);
    expect(sortLatencyRows(rows, 'p50', true).map((r) => r.model)).toEqual(['fast', 'slow']);
    expect(sortLatencyRows(rows, 'effort', false).map((r) => r.effort)).toEqual(['low', 'high']);
  });
});

describe('joinLatency, trend gaps, filters, and formatters', () => {
  it('joins older and newer latency buckets across scrollback pages and preserves empty-bucket gaps', () => {
    const olderCell = makeCell({ model: 'm1', effort: 'high', n: 1 });
    const newerCell = makeCell({ model: 'm1', effort: 'high', n: 2 });
    const older = emptySeries('2026-11-05T00:00:00Z', '2026-11-05T00:45:00Z', 3, {
      summaryGamma: LATENCY_SUMMARY_GAMMA,
      bucketGamma: LATENCY_BUCKET_GAMMA,
      summary: [olderCell],
      buckets: [{ bucket: 1, cell: 0, ttft: buildHistogram([400], LATENCY_BUCKET_GAMMA) }],
    });
    const newer = emptySeries('2026-11-05T00:45:00Z', '2026-11-05T01:30:00Z', 3, {
      summaryGamma: LATENCY_SUMMARY_GAMMA,
      bucketGamma: LATENCY_BUCKET_GAMMA,
      summary: [newerCell],
      buckets: [
        { bucket: 0, cell: 0, ttft: buildHistogram([600, 700, 900], LATENCY_BUCKET_GAMMA) },
        { bucket: 2, cell: 0, ttft: buildHistogram([500], LATENCY_BUCKET_GAMMA) },
      ],
    });
    const joined = joinSeries(older, newer);
    expect(joined.latency?.summary).toHaveLength(1);
    expect(joined.latency?.summary?.[0].n).toBe(3);
    expect(joined.latency?.buckets?.map((b) => b.bucket)).toEqual([1, 3, 5]);

    const filters = { scope: 'all' as const, host: 'all', provider: 'all', route: 'all' as const };
    const rows = buildLatencyRows(newer.latency, filters, 'ttft');
    const trend = buildLatencyTrend(
      [{ from: Date.parse(older.from), to: Date.parse(older.to), count: 3, series: older }],
      newer,
      rows,
      rows[0].key,
      filters,
      'ttft',
    );
    expect(trend.count).toBe(6);
    expect(trend.showBand).toBe(true);
    expect(trendPointAt(trend.series[0], 0)).toBeUndefined();
    expect(trendPointAt(trend.series[0], 1)?.n).toBe(1);
    expect(trendPointAt(trend.series[0], 2)).toBeUndefined();
    expect(trendPointAt(trend.series[0], 3)?.n).toBe(3);
    expect(trendPointAt(trend.series[0], 3)?.p95).toBeDefined();
    expect(trendPointAt(trend.series[0], 4)).toBeUndefined();
    expect(trendPointAt(trend.series[0], 5)?.n).toBe(1);

    expect(joinLatency(undefined, 3, undefined)).toBeUndefined();
  });

  it('derives dynamic filter options, overall median TTFT, and readable value formats', () => {
    const s = emptySeries('2026-11-05T00:00:00Z', '2026-11-05T01:00:00Z', 4, {
      summaryGamma: LATENCY_SUMMARY_GAMMA,
      bucketGamma: LATENCY_BUCKET_GAMMA,
      summary: [
        makeCell({
          provider: 'p1',
          providerName: 'Prov A',
          route: 'gateway',
          n: 20,
          subagent: false,
        }),
        makeCell({ provider: 'p2', providerName: 'Prov B', route: 'local', n: 5, subagent: true }),
      ],
    });
    s.hosts = [
      { host: 'mac', name: 'Mac', included: true },
      { host: 'vm', name: 'vm-alex', included: true },
      { host: 'off', name: 'offline', included: false },
    ];
    const opts = latencyFilterOptions(s, 'all');
    expect(opts.providers.map((p) => p.name)).toEqual(['Prov A', 'Prov B']);
    expect(opts.routes).toEqual(['gateway', 'direct', 'local']);
    expect(opts.hosts.map((h) => h.name)).toEqual(['Mac', 'vm-alex']);
    expect(overallMedianTtft(s, 'all')).toBeGreaterThan(0);

    expect(formatDurationMs(undefined)).toBe('–');
    expect(formatDurationMs(420)).toBe('420 ms');
    expect(formatDurationMs(1_450)).toBe('1.45s');
    expect(formatDurationMs(12_340)).toBe('12.3s');
    expect(formatDurationMs(75_000)).toBe('1m 15s');
    expect(formatDecodeTps(undefined)).toBe('–');
    expect(formatDecodeTps(54.2)).toBe('54.2/s');
    expect(formatDecodeTps(142.6)).toBe('143/s');
  });

  it('includes history-only models absent from live (even when live summary is empty)', () => {
    const olderCell = makeCell({
      model: 'yesterday-only-model',
      effort: 'high',
      provider: 'anthropic',
      providerName: 'Anthropic',
      n: 4,
    });
    const older = emptySeries('2026-11-04T00:00:00Z', '2026-11-04T01:00:00Z', 4, {
      summaryGamma: LATENCY_SUMMARY_GAMMA,
      bucketGamma: LATENCY_BUCKET_GAMMA,
      summary: [olderCell],
      buckets: [
        { bucket: 1, cell: 0, ttft: buildHistogram([450, 500, 600], LATENCY_BUCKET_GAMMA) },
        { bucket: 3, cell: 0, ttft: buildHistogram([700], LATENCY_BUCKET_GAMMA) },
      ],
    });
    const live = emptySeries('2026-11-04T01:00:00Z', '2026-11-04T02:00:00Z', 4, {
      summaryGamma: LATENCY_SUMMARY_GAMMA,
      bucketGamma: LATENCY_BUCKET_GAMMA,
      summary: [],
      buckets: [],
    });
    const filters = { scope: 'all' as const, host: 'all', provider: 'all', route: 'all' as const };
    const rows = buildLatencyRows(live.latency, filters, 'ttft');
    expect(rows).toEqual([]);
    const trend = buildLatencyTrend(
      [{ from: Date.parse(older.from), to: Date.parse(older.to), count: 4, series: older }],
      live,
      rows,
      null,
      filters,
      'ttft',
    );
    expect(trend.series).toHaveLength(1);
    expect(trend.series[0].label).toContain('yesterday-only-model');
    expect(trendPointAt(trend.series[0], 1)?.n).toBe(3);
    expect(trendPointAt(trend.series[0], 3)?.n).toBe(1);
    expect(trend.max).toBeGreaterThan(0);
  });

  it('sorts the n column by displayed metricN rather than total call count n', () => {
    const latency: AnalyticsLatency = {
      summaryGamma: LATENCY_SUMMARY_GAMMA,
      bucketGamma: LATENCY_BUCKET_GAMMA,
      summary: [
        makeCell({
          model: 'legacy-heavy',
          n: 100,
          firstVisible: buildHistogram([1200], LATENCY_SUMMARY_GAMMA),
        }),
        makeCell({
          model: 'modern-ten',
          n: 10,
          firstVisible: buildHistogram(
            [400, 420, 440, 460, 480, 500, 520, 540, 560, 580],
            LATENCY_SUMMARY_GAMMA,
          ),
        }),
      ],
    };
    const rows = buildLatencyRows(
      latency,
      { scope: 'all', host: 'all', provider: 'all', route: 'all' },
      'firstVisible',
    );
    expect(sortLatencyRows(rows, 'n', true).map((r) => [r.model, r.metricN])).toEqual([
      ['modern-ten', 10],
      ['legacy-heavy', 1],
    ]);
    expect(sortLatencyRows(rows, 'n', false).map((r) => [r.model, r.metricN])).toEqual([
      ['legacy-heavy', 1],
      ['modern-ten', 10],
    ]);
  });

  it('keeps 30d/15m multi-page trend aggregation within the 16 ms interaction budget', () => {
    // 30d/15m multi-page multi-host stress scenario:
    // live + 2 retained history pages, 2880 buckets/page, 4 models x 2 hosts, 3 samples/bucket.
    const count = 2_880;
    const sampleHist = buildHistogram([400, 650, 950], LATENCY_BUCKET_GAMMA);
    const makePage = (startMs: number): AnalyticsSeries => {
      const summary: LatencyCell[] = [];
      const models = ['m1', 'm2', 'm3', 'm4'];
      const hosts = ['mac', 'vm'];
      for (const model of models) {
        for (const host of hosts) {
          summary.push(
            makeCell({
              host,
              model,
              effort: 'high',
              n: count * 3,
            }),
          );
        }
      }
      const buckets = [];
      for (let b = 0; b < count; b++) {
        for (let c = 0; c < summary.length; c++) {
          buckets.push({
            bucket: b,
            cell: c,
            ttft: sampleHist,
            total: sampleHist,
          });
        }
      }
      return emptySeries(
        new Date(startMs).toISOString(),
        new Date(startMs + count * 900_000).toISOString(),
        count,
        {
          summaryGamma: LATENCY_SUMMARY_GAMMA,
          bucketGamma: LATENCY_BUCKET_GAMMA,
          summary,
          buckets,
        },
      );
    };

    const base = Date.parse('2026-10-01T00:00:00Z');
    const step = count * 900_000;
    const p0 = makePage(base);
    const p1 = makePage(base + step);
    const live = makePage(base + 2 * step);
    const pages = [
      { from: base, to: base + step, count, series: p0 },
      { from: base + step, to: base + 2 * step, count, series: p1 },
    ];
    const filters = { scope: 'all' as const, host: 'all', provider: 'all', route: 'all' as const };
    const rows = buildLatencyRows(live.latency, filters, 'ttft');

    // Warmup populates immutable page caches; subsequent pins/unpins and refreshes stay well < 16 ms.
    for (let i = 0; i < 5; i++) {
      buildLatencyTrend(pages, live, rows, null, filters, 'ttft');
    }

    const warmSamples: number[] = [];
    for (let i = 0; i < 30; i++) {
      const pin = i % 2 === 0 ? rows[0].key : null;
      const t0 = performance.now();
      const tr = buildLatencyTrend(pages, live, rows, pin, filters, 'ttft');
      const dt = performance.now() - t0;
      expect(tr.count).toBe(count * 3);
      warmSamples.push(dt);
    }
    warmSamples.sort((a, b) => a - b);
    const median = warmSamples[Math.floor(warmSamples.length / 2)];
    const p95 = warmSamples[Math.floor(warmSamples.length * 0.95)];
    expect(median).toBeLessThan(8);
    expect(p95).toBeLessThan(16);

    // A metric toggle misses the page cache and re-aggregates all 3 pages.
    const cold = buildLatencyTrend(pages, live, rows, null, filters, 'total');
    expect(cold.series).toHaveLength(4);
    // Time that cache miss on copies of the same pages, since the cache is keyed by series
    // identity. A fresh process runs the first passes in V8's baseline tiers, several times
    // slower, until a background compile lands, so one first-pass sample measures the
    // runner's load rather than the aggregation. Warm up, then hold the median of repeated
    // samples to the frame budget. Count the CPU time the pass uses: on a shared runner,
    // wall time also counts the time other processes hold the core.
    const coldSamples: number[] = [];
    for (let i = 0; i < 20; i++) {
      const copies = pages.map((page) => ({ ...page, series: { ...page.series } }));
      const liveCopy = { ...live };
      const cpu0 = process.cpuUsage();
      const miss = buildLatencyTrend(copies, liveCopy, rows, null, filters, 'total');
      const cpu = process.cpuUsage(cpu0);
      expect(miss.series).toHaveLength(4);
      if (i >= 5) coldSamples.push((cpu.user + cpu.system) / 1000);
    }
    coldSamples.sort((a, b) => a - b);
    expect(coldSamples[Math.floor(coldSamples.length / 2)]).toBeLessThan(16);
    // Verify 2-host merged bucket quantile matches exact mergeHistograms + histogramQuantile.
    const mergedExpected = mergeHistograms(sampleHist, sampleHist);
    const pt = trendPointAt(cold.series[0], 0)!;
    expect(pt.n).toBe(6);
    expect(pt.p50).toBeCloseTo(histogramQuantile(mergedExpected, 0.5, LATENCY_BUCKET_GAMMA)!, 1);
    expect(pt.p95).toBeCloseTo(histogramQuantile(mergedExpected, 0.95, LATENCY_BUCKET_GAMMA)!, 1);
  });
});
