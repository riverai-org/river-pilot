import { expect, it } from 'vitest';
import { prCheckPreview, prMergeTokens } from '../src/prMergeTokens';
import type { PullRequest } from '../src/types';

const pr: PullRequest = {
  id: 'pr',
  threadId: 'owner',
  url: 'https://github.com/owner/repo/pull/1',
  title: 'Change',
  number: 1,
  state: 'OPEN',
  isDraft: false,
  headRefName: 'work',
  headRefOid: 'abc',
  baseRefName: 'main',
  checks: 'passed',
  checkDetails: [],
  reviewDecision: '',
  mergeable: 'UNKNOWN',
  mergeStateStatus: 'UNKNOWN',
  mergedAt: null,
  lastCheckedAt: '',
  error: null,
};
const checks = (count: number, state: 'failed' | 'pending' = 'failed') =>
  Array.from({ length: count }, (_, index) => ({
    name: `Check ${index + 1}`,
    link: `https://github.com/owner/repo/actions/runs/${index + 1}`,
    state,
  }));
const labels = (patch: Partial<PullRequest>) =>
  prMergeTokens({ ...pr, ...patch }).map((token) => token.label);

it('omits zero counts and unknown merge state without claiming readiness', () => {
  expect(prMergeTokens(pr)).toEqual([]);
  expect(labels({ checks: 'unknown', reviewDecision: 'UNKNOWN', unresolvedReviews: 0 })).toEqual(
    [],
  );
});

it('orders failing, pending, review issues, and conflicts independently of check order', () => {
  expect(
    labels({
      checks: 'failed',
      checkDetails: [...checks(3, 'pending'), ...checks(22)],
      unresolvedReviews: 2,
      reviewDecision: 'REVIEW_REQUIRED',
      mergeable: 'CONFLICTING',
      mergeStateStatus: 'DIRTY',
    }),
  ).toEqual(['22 failing', '3 pending', '2 review issues', 'conflicts']);
});

it('reports review requirements only without known review issues', () => {
  expect(labels({ reviewDecision: 'REVIEW_REQUIRED' })).toEqual(['review required']);
  expect(labels({ unresolvedReviews: 1, reviewDecision: 'REVIEW_REQUIRED' })).toEqual([
    '1 review issue',
  ]);
});

it('keeps missing check details honest instead of inventing counts', () => {
  expect(labels({ checks: 'failed' })).toEqual(['checks failed']);
  expect(labels({ checks: 'pending' })).toEqual(['checks pending']);
});

it('retains explicit merge-ready proof in the same token order', () => {
  expect(labels({ readyToMerge: true, reviewDecision: 'APPROVED' })).toEqual([
    '0 failed',
    '0 pending',
    'approved',
    'mergeable',
    'awaiting your merge',
  ]);
  expect(labels({ readyToMerge: true })[2]).toBe('no review required');
});

it('keeps errors in detail rather than expanding the status line', () => {
  const error = 'Forge request failed with a response that needs investigation';
  expect(prMergeTokens({ ...pr, error })).toEqual([
    { kind: 'error', label: 'status unavailable', detail: error },
  ]);
});

it.each([0, 1, 8, 9, 22])('caps %i check names at eight with an exact remainder', (count) => {
  const items = checks(count);
  const preview = prCheckPreview(items);
  expect(preview.checks).toEqual(items.slice(0, 8));
  expect(preview.more).toBe(count > 8 ? `+${count - 8} more` : null);
});

it('shows a queued PR as queued, not awaiting a merge, and an ejected one with its reason', () => {
  const ready = { readyToMerge: true, mergeable: 'MERGEABLE', mergeStateStatus: 'CLEAN' };
  expect(
    labels({
      ...ready,
      mergeQueue: { state: 'queued', position: 2, entryState: 'QUEUED', enqueuedAt: '' },
    }),
  ).toEqual(['queued to merge (position 2)']);
  expect(
    labels({
      ...ready,
      error: 'gh failed',
      mergeQueue: { state: 'queued', position: null, entryState: 'QUEUED', enqueuedAt: '' },
    }),
  ).toEqual(['queued to merge', 'status unavailable']);
  const ejected = prMergeTokens({
    ...pr,
    ...ready,
    mergeQueue: { state: 'ejected', reason: 'failed_checks', at: '' },
  });
  expect(ejected.map((token) => token.label)).toEqual([
    '0 failed',
    '0 pending',
    'no review required',
    'mergeable',
    'removed from merge queue',
    'awaiting your merge',
  ]);
  expect(ejected.find((token) => token.kind === 'queue')?.detail).toBe('failed checks');
  expect(
    labels({
      mergeable: 'CONFLICTING',
      mergeQueue: { state: 'ejected', reason: 'merge_conflict', at: '' },
    }),
  ).toEqual(['conflicts', 'removed from merge queue']);
});
