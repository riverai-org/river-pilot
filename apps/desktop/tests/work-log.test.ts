import { describe, expect, it } from 'vitest';
import {
  localDate,
  matchingEntries,
  plannedGroups,
  workWarpGroups,
  workBounds,
  workDays,
  workEntries,
  workGroups,
  workKinds,
  workRange,
  workSummary,
  type WorkReport,
} from '../src/workLog';

const report = {
  from: new Date(2026, 8, 21).toISOString(),
  to: new Date(2026, 8, 28).toISOString(),
  coverage: 'Recorded completions and observed merges; not deployment evidence.',
  warps: [
    { id: 'infra', name: 'Infrastructure', color: 0 },
    { id: 'app', name: 'Application', color: 1 },
    { id: 'empty', name: 'Empty warp', color: 2 },
  ],
  threads: [
    { id: 'a', title: 'Scheduler', warp: 'infra' },
    { id: 'b', title: 'Studio', warp: 'app' },
    { id: 'c', title: 'Operator', warp: 'infra' },
    { id: 'd', title: 'Research', warp: null },
  ],
  outcomes: [
    {
      id: '1',
      threadId: 'a',
      title: 'Retry jobs safely',
      kind: 'bug',
      state: 'completed',
      currentState: 'completed',
      occurredAt: '2026-09-22T12:00:00Z',
      evidence: ['tests/retry.rs'],
    },
    {
      id: '2',
      threadId: 'b',
      title: 'Investigate input latency',
      kind: 'investigation',
      state: 'completed',
      currentState: 'planned',
      occurredAt: '2026-09-23T12:00:00Z',
      evidence: ['latency.csv'],
    },
    {
      id: '3',
      threadId: 'a',
      title: 'Unused approach',
      kind: 'feature',
      state: 'abandoned',
      currentState: 'abandoned',
      occurredAt: '2026-09-23T12:00:00Z',
      evidence: [],
    },
  ],
  merges: [
    {
      id: 'pr',
      threadId: 'a',
      title: 'Add retry limits',
      occurredAt: '2026-09-24T12:00:00Z',
      url: 'https://github.com/river-pilot/repo/pull/1',
    },
  ],
  planned: [{ id: 'next', threadId: 'b', title: 'Trace focus changes', state: 'planned' }],
} as WorkReport;

describe('work log dates', () => {
  it('uses inclusive local calendar days, including across month and year boundaries', () => {
    const now = new Date(2026, 0, 1, 15);
    expect(workRange('today', now)).toEqual({ from: '2026-01-01', to: '2026-01-01' });
    expect(workRange('yesterday', now)).toEqual({ from: '2025-12-31', to: '2025-12-31' });
    expect(workRange('seven', now)).toEqual({ from: '2025-12-26', to: '2026-01-01' });
    expect(workRange('week', now)).toEqual({ from: '2025-12-22', to: '2025-12-28' });
  });
  it('uses the previous Monday through Sunday for a weekly journal', () => {
    for (const day of [21, 23, 27]) {
      expect(workRange('week', new Date(2026, 8, day))).toEqual({
        from: '2026-09-14',
        to: '2026-09-20',
      });
    }
  });
  it('turns inclusive dates into local-midnight half-open boundaries across DST', () => {
    for (const [from, through, next] of [
      ['2026-03-08', '2026-03-08', '2026-03-09'],
      ['2026-10-31', '2026-11-01', '2026-11-02'],
    ]) {
      const bounds = workBounds(from, through);
      expect(localDate(new Date(bounds.from))).toBe(from);
      expect(localDate(new Date(bounds.to))).toBe(next);
      expect(new Date(bounds.from).getHours()).toBe(0);
      expect(new Date(bounds.to).getHours()).toBe(0);
    }
  });
  it.each([
    ['', '2026-01-01'],
    ['invalid', 'invalid'],
    ['2026-02-30', '2026-03-01'],
    ['2026-02-01', '2026-01-01'],
  ])('rejects invalid windows %s – %s', (from, to) => {
    expect(() => workBounds(from, to)).toThrow();
  });
});

describe('work log summaries', () => {
  it('groups current plans by warp and then thread, with unwarped work last', () => {
    const planned = ['d', 'c', 'b', 'a', 'c', 'missing'].map((threadId, index) => ({
      ...report.planned[0],
      id: `plan-${index}`,
      threadId,
    }));
    const next = { ...report, planned };
    const groups = workWarpGroups(next, plannedGroups(next));
    expect(groups.map((group) => group.id)).toEqual(['infra', 'app', null]);
    expect(groups.map((group) => group.threads.map((thread) => thread.id))).toEqual([
      ['c', 'a'],
      ['b'],
      ['d', 'missing'],
    ]);
    expect(groups[0].threads[0].entries.map((entry) => entry.id)).toEqual(['plan-1', 'plan-4']);
    expect(groups[2].title).toBe('Unwarped threads');
    expect(workWarpGroups(next, plannedGroups(next, 'b')).map((group) => group.id)).toEqual([
      'app',
    ]);
    expect(plannedGroups(next, 'absent')).toEqual([]);
  });
  it('keeps completion dates and evidence within each warp and thread', () => {
    const groups = workWarpGroups(report, workGroups(report));
    expect(groups.map((group) => group.id)).toEqual(['infra', 'app']);
    expect(groups[0].threads[0].entries[0]).toMatchObject({
      id: 'pr',
      at: report.merges[0].occurredAt,
      evidence: [report.merges[0].url],
    });
    const unwarped = { ...report, warps: [] };
    expect(workWarpGroups(unwarped, workGroups(unwarped)).map((group) => group.id)).toEqual([null]);
  });
  it('exports the same warp and thread hierarchy for completions and plans', () => {
    const next = {
      ...report,
      planned: [...report.planned, { ...report.planned[0], id: 'loose', threadId: 'd' }],
    };
    const all = workSummary(next);
    const [completed, planned] = all.split('## Up next · current plans');
    expect(completed).toContain('### Infrastructure\n\n#### Scheduler');
    expect(completed).toContain('### Application\n\n#### Studio');
    expect(planned).toContain('### Application\n\n#### Studio');
    expect(planned).toContain('### Unwarped threads\n\n#### Research');
    expect(all).not.toContain('Empty warp');
    const scoped = workSummary(next, 'b');
    expect(scoped).not.toContain('### Application');
    expect(scoped).not.toContain('Research');
    expect(scoped).not.toContain('Scheduler');
    expect(scoped.split('### Studio')).toHaveLength(3);
    const absent = workSummary(next, 'absent');
    expect(absent).toContain('No planned results recorded.');
    expect(absent).not.toContain(report.outcomes[0].title);
  });
  it('groups completed outcomes and merges by owner, most recent first', () => {
    const groups = workGroups(report);
    expect(groups.map((group) => group.id)).toEqual(['a', 'b']);
    expect(groups[0].entries.map((entry) => entry.id)).toEqual(['pr', '1']);
    expect(groups[1].entries[0].currentState).toBe('planned');
    expect(workGroups(report, 'b').map((group) => group.id)).toEqual(['b']);
    expect(workGroups(report, 'missing')).toEqual([]);
  });
  it('exports scoped evidence and current plans without abandoned attempts', () => {
    const all = workSummary(report);
    for (const reference of ['tests/retry.rs', 'latency.csv', report.merges[0].url])
      expect(all).toContain(reference);
    expect(all).toContain(report.planned[0].title);
    expect(all).not.toContain(report.outcomes[2].title);
    const scoped = workSummary(report, 'b');
    expect(scoped).toContain(report.threads[1].title);
    expect(scoped).toContain(report.outcomes[1].title);
    expect(scoped).toContain(report.planned[0].title);
    expect(scoped).not.toContain(report.threads[0].title);
    expect(scoped).not.toContain(report.merges[0].url);
  });
});

describe('work log history', () => {
  const entry = (id: string, at: Date) => ({
    id,
    threadId: 'a',
    title: id,
    kind: 'feature' as const,
    at: at.toISOString(),
    evidence: [],
  });
  it('splits days at local midnight and names today and yesterday', () => {
    const now = new Date(2026, 10, 16, 0, 30);
    const days = workDays(
      [
        entry('just after midnight', new Date(2026, 10, 16, 0, 1)),
        entry('just before midnight', new Date(2026, 10, 15, 23, 59)),
        entry('yesterday morning', new Date(2026, 10, 15, 8)),
        entry('earlier', new Date(2026, 10, 14, 12)),
      ],
      now,
    );
    expect(days.map((day) => [day.date, day.relative, day.entries.map((item) => item.id)])).toEqual(
      [
        ['2026-11-16', 'today', ['just after midnight']],
        ['2026-11-15', 'yesterday', ['just before midnight', 'yesterday morning']],
        ['2026-11-14', undefined, ['earlier']],
      ],
    );
  });
  it('keeps a week that spans a month end in order, with yesterday in the old month', () => {
    const now = new Date(2026, 10, 1, 9);
    const week = [1, 0, -1, -3, -5].map((day) => entry(`day ${day}`, new Date(2026, 10, day, 12)));
    const days = workDays(week, now);
    expect(days.map((day) => day.date)).toEqual([
      '2026-11-01',
      '2026-10-31',
      '2026-10-30',
      '2026-10-28',
      '2026-10-26',
    ]);
    expect(days.map((day) => day.relative)).toEqual([
      'today',
      'yesterday',
      undefined,
      undefined,
      undefined,
    ]);
  });
  it('lists entries newest first and ties a result to the merge it cites', () => {
    const cited = {
      ...report,
      outcomes: [{ ...report.outcomes[0], evidence: [report.merges[0].url] }, report.outcomes[1]],
      merges: [{ ...report.merges[0], number: 7 }],
    };
    const entries = workEntries(cited);
    expect(entries.map((item) => item.id)).toEqual(['pr', '2', '1']);
    expect(entries.map((item) => item.pr?.number)).toEqual([7, undefined, 7]);
    expect(workEntries(cited, 'b').map((item) => item.id)).toEqual(['2']);
  });
  it('offers the kinds present and filters by kind, title, evidence and thread title', () => {
    const entries = workEntries(report);
    expect(workKinds(entries)).toEqual(['bug', 'investigation', 'merged PR']);
    const ids = (query: string, kind?: 'bug' | 'merged PR') =>
      matchingEntries(report, entries, { query, kind }).map((item) => item.id);
    expect(ids('')).toEqual(['pr', '2', '1']);
    expect(ids(' RETRY ')).toEqual(['pr', '1']);
    expect(ids('retry', 'bug')).toEqual(['1']);
    expect(ids('latency.csv')).toEqual(['2']);
    expect(ids('scheduler')).toEqual(['pr', '1']);
    expect(ids('studio', 'merged PR')).toEqual([]);
  });
});
