import type { Milestone, PullRequest, Thread } from '../../types';
import type { WorkReport } from '../../workLog';

/**
 * A week of results for the sample project's threads, dated back from `now`
 * so the report always falls inside the default seven-day range.
 */
export function historyReport(threads: Thread[], now = new Date()): WorkReport {
  const at = (daysAgo: number, hour: number, minute: number) =>
    new Date(
      now.getFullYear(),
      now.getMonth(),
      now.getDate() - daysAgo,
      hour,
      minute,
    ).toISOString();
  const owner = (index: number) => threads[index % threads.length].id;
  const merged = 'https://github.com/example/tidewatch/pull/10';
  const result = (
    id: string,
    thread: number,
    kind: Milestone['kind'],
    title: string,
    occurredAt: string,
    evidence: string[],
  ) => ({
    id,
    threadId: owner(thread),
    title,
    kind,
    state: 'completed' as const,
    currentState: 'completed',
    evidence,
    area: 'cli',
    at: occurredAt,
    occurredAt,
    revision: 1,
  });
  return {
    from: at(6, 0, 0),
    to: at(-1, 0, 0),
    coverage:
      'Results threads recorded and merges River Pilot saw. A merge does not confirm a deployment.',
    threads,
    warps: [],
    outcomes: [
      result(
        'explained',
        2,
        'investigation',
        'Explained how extrema() finds high and low waters',
        at(0, 9, 44),
        ['src/extrema.ts'],
      ),
      result('carry', 1, 'bug', 'Fixed the formatDuration carry into the hour', at(0, 9, 40), [
        'tests/format.test.ts',
      ]),
      result('json', 3, 'feature', 'Added --json output to the tide table', at(1, 17, 12), [
        'src/table.ts',
      ]),
      result('node', 1, 'cleanup', 'Moved to Node 22 and dropped the Node 18 shims', at(1, 11, 5), [
        merged,
      ]),
      result(
        'bench',
        2,
        'benchmark',
        'Measured extrema() at 0.4 ms per day of samples',
        at(4, 10, 15),
        ['bench/extrema.txt'],
      ),
      result(
        'triage',
        3,
        'triage',
        'Sorted 6 open issues into three threads of work',
        at(4, 9, 2),
        [],
      ),
    ],
    merges: [
      {
        id: 'pr-10',
        threadId: owner(1),
        url: merged,
        title: 'Bump Node to 22',
        number: 10,
        state: 'MERGED',
        mergedAt: at(1, 14, 31),
        occurredAt: at(1, 14, 31),
      } as PullRequest & { occurredAt: string },
    ],
    planned: [
      {
        id: 'third-station',
        threadId: owner(3),
        title: 'Add a third tide station',
        kind: 'feature',
        state: 'planned',
        evidence: [],
        area: 'cli',
        at: at(0, 8, 0),
        revision: 1,
      },
    ],
  };
}
