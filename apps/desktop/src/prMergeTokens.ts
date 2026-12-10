import type { PullRequest } from './types';

type Check = NonNullable<PullRequest['checkDetails']>[number];
export interface PrMergeToken {
  kind: string;
  label: string;
  checks?: Check[];
  detail?: string;
}

function queueToken(pr: PullRequest): PrMergeToken | null {
  const queue = pr.mergeQueue;
  if (queue?.state === 'queued')
    return {
      kind: 'queue',
      label: queue.position ? `queued to merge (position ${queue.position})` : 'queued to merge',
    };
  if (queue?.state === 'ejected')
    return {
      kind: 'queue',
      label: 'removed from merge queue',
      detail: queue.reason ? queue.reason.replaceAll('_', ' ') : undefined,
    };
  return null;
}

/**
 * Checks that gate the merge: when any check is marked `required`, only required
 * checks gate; when every listed check is explicitly non-required (`required === false`)
 * (as in a lean snapshot whose passed/cancelled required checks were stripped, or an
 * unprotected repo), only entries consistent with `pr.checks` gate; otherwise every check gates.
 */
export function gatingChecks(pr: Pick<PullRequest, 'checks' | 'checkDetails'>): Check[] {
  const checks = pr.checkDetails ?? [];
  if (checks.some((check) => check.required === true)) {
    return checks.filter((check) => check.required === true);
  }
  if (checks.length > 0 && checks.every((check) => check.required === false)) {
    return checks.filter((check) => {
      if (check.state === 'failed') return pr.checks === 'failed';
      if (check.state === 'pending') return pr.checks === 'failed' || pr.checks === 'pending';
      return true;
    });
  }
  return checks;
}

export function prMergeTokens(pr: PullRequest): PrMergeToken[] {
  const queue = queueToken(pr);
  const error: PrMergeToken[] = pr.error
    ? [{ kind: 'error', label: 'status unavailable', detail: pr.error }]
    : [];
  if (queue && pr.mergeQueue?.state === 'queued') return [queue, ...error];
  if (pr.readyToMerge)
    return [
      { kind: 'failed', label: '0 failed', checks: [] },
      { kind: 'pending', label: '0 pending', checks: [] },
      {
        kind: 'review',
        label: pr.reviewDecision === 'APPROVED' ? 'approved' : 'no review required',
      },
      { kind: 'merge', label: 'mergeable' },
      ...(queue ? [queue] : []),
      { kind: 'ready', label: 'awaiting your merge' },
    ];

  const gating = gatingChecks(pr);
  const tokens: PrMergeToken[] = [];
  for (const state of ['failed', 'pending'] as const) {
    const checks = gating.filter((check) => check.state === state);
    if (checks.length || pr.checks === state)
      tokens.push({
        kind: state,
        label: checks.length
          ? `${checks.length} ${state === 'failed' ? 'failing' : 'pending'}`
          : `checks ${state}`,
        checks,
      });
  }
  const reviewIssues = pr.unresolvedReviews ?? 0;
  if (reviewIssues)
    tokens.push({
      kind: 'review',
      label: `${reviewIssues} review ${reviewIssues === 1 ? 'issue' : 'issues'}`,
    });
  else if (pr.reviewDecision === 'CHANGES_REQUESTED')
    tokens.push({ kind: 'review', label: 'changes requested' });
  else if (pr.reviewDecision === 'REVIEW_REQUIRED')
    tokens.push({ kind: 'review', label: 'review required' });
  if (pr.mergeable === 'CONFLICTING' || pr.mergeStateStatus === 'DIRTY')
    tokens.push({ kind: 'merge', label: 'conflicts' });
  else if (pr.mergeStateStatus === 'BEHIND') tokens.push({ kind: 'merge', label: 'behind base' });
  if (queue) tokens.push(queue);
  if (pr.isDraft) tokens.push({ kind: 'draft', label: 'draft' });
  return [...tokens, ...error];
}

export function prCheckPreview(checks: Check[]) {
  const visible = checks.slice(0, 8);
  const remaining = checks.length - visible.length;
  return { checks: visible, more: remaining ? `+${remaining} more` : null };
}
