import type { PrIndex } from '../../prIndex';
import type { Batch } from '../../rows';
import type { PullRequest, StatusActivity, Thread } from '../../types';
import { emptyStatus } from './inbox';

/**
 * What the Overview and Pull requests pages read, written by hand for the
 * sample project: one thread working and one asking, and a pull request in
 * each group, one merged. Not recorded from a host.
 */
export function overviewRows(rows: Batch): Batch {
  const statuses: Thread['status'][] = ['idle', 'idle', 'running', 'waiting'];
  let thread = 0;
  return {
    ...rows,
    entries: rows.entries.map((entry) =>
      entry.tbl === 'threads' && entry.row
        ? {
            ...entry,
            row: {
              ...entry.row,
              body: {
                ...(entry.row.body as Thread),
                status: statuses[thread++ % statuses.length],
              },
            },
          }
        : entry,
    ),
  };
}

export function overviewPrs(threads: Thread[]): PrIndex {
  // Checked just now, so the lab shows each state as current and not stale.
  const checked = new Date(Date.now() - 20_000).toISOString();
  const pr = (number: number, owner: number, title: string, extra: Partial<PullRequest>) => {
    const thread = threads[owner % threads.length];
    return {
      id: `lab-pr-${number}`,
      threadId: thread.id,
      url: `https://github.com/example/tidewatch/pull/${number}`,
      title,
      number,
      state: 'OPEN',
      isDraft: false,
      headRefName: `river-pilot/change-${number}`,
      headRefOid: '',
      baseRefName: 'main',
      reviewDecision: '',
      checks: 'passed',
      mergeable: 'MERGEABLE',
      mergedAt: null,
      lastCheckedAt: checked,
      error: null,
      ...extra,
    } satisfies PullRequest;
  };
  const check = (name: string, state: 'passed' | 'failed' | 'pending') => ({
    name,
    state,
    link: `https://github.com/example/tidewatch/actions/${name}`,
  });
  return {
    threads: threads.map(({ id, title }) => ({ id, title })),
    prs: [
      pr(12, 1, 'Fix formatDuration rounding', {
        readyToMerge: true,
        reviewDecision: 'APPROVED',
        checkDetails: [check('test', 'passed'), check('lint', 'passed')],
      }),
      pr(15, 2, 'Port the CLI to TypeScript', {
        isDraft: true,
        checks: 'failed',
        checkDetails: [check('typecheck', 'failed'), check('test', 'passed')],
      }),
      pr(14, 3, 'Document the station file format', { reviewDecision: 'CHANGES_REQUESTED' }),
      pr(11, 0, 'Tide table JSON output', {
        reviewDecision: 'APPROVED',
        mergeQueue: { state: 'queued', position: 2, entryState: 'QUEUED', enqueuedAt: checked },
      }),
      pr(16, 2, 'Cache the harmonic constants', { reviewDecision: 'REVIEW_REQUIRED' }),
      pr(9, 1, 'Add the extrema search', { state: 'MERGED', mergedAt: checked }),
    ],
  };
}

export const overviewStatus: StatusActivity = {
  ...emptyStatus,
  stats: { ...emptyStatus.stats, prs: { open: 5, green: 3, awaitingApproval: 1 } },
};
