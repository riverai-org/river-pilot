import { gatingChecks } from './prMergeTokens';
import type { PullRequest } from './types';

/**
 * What happens next to an open pull request. `ready` asks the user to merge,
 * `blocked` belongs to its thread, `flight` needs nobody, and `other` is open
 * with none of those reported.
 */
export type PrGroup = 'ready' | 'blocked' | 'flight' | 'other';

export const PR_GROUPS: { id: PrGroup; name: string }[] = [
  { id: 'ready', name: 'Ready to merge' },
  { id: 'blocked', name: 'Blocked' },
  { id: 'flight', name: 'In flight' },
  { id: 'other', name: 'Not ready' },
];

/**
 * The group of an open pull request, from the fields `prMergeTokens` words
 * its state from. Ready is the host's own `readyToMerge`; nothing here
 * decides readiness. A queued pull request is in flight whatever else it
 * reports, as its tokens say only "queued".
 */
export function prGroup(pr: PullRequest): PrGroup {
  if (pr.mergeQueue?.state === 'queued') return 'flight';
  if (pr.readyToMerge) return 'ready';
  const gating = gatingChecks(pr);
  const checks = (state: 'failed' | 'pending') =>
    pr.checks === state || gating.some((check) => check.state === state);
  if (
    checks('failed') ||
    (pr.unresolvedReviews ?? 0) > 0 ||
    pr.reviewDecision === 'CHANGES_REQUESTED' ||
    pr.mergeable === 'CONFLICTING' ||
    pr.mergeStateStatus === 'DIRTY'
  )
    return 'blocked';
  if (pr.autoMerge || checks('pending')) return 'flight';
  return 'other';
}

const SEGMENT_NAMES: Record<string, string> = { OPEN: 'Open', MERGED: 'Merged', CLOSED: 'Closed' };

/**
 * The states to offer as segments: Open always, then each other state some
 * pull request is in, the ones GitHub names first.
 */
export function prSegments(prs: readonly PullRequest[]): { state: string; name: string }[] {
  const present = new Set(prs.map((pr) => pr.state));
  const states = [
    'OPEN',
    ...['MERGED', 'CLOSED'].filter((state) => present.has(state)),
    ...[...present].filter((state) => !(state in SEGMENT_NAMES)).sort(),
  ];
  return states.map((state) => ({ state, name: SEGMENT_NAMES[state] ?? state.toLowerCase() }));
}
