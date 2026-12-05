import { describe, expect, it } from 'vitest';
import { visiblePullRequests } from '../src/PullRequests';
import type { PullRequest } from '../src/types';

const prs = [
  { id: 'a-open', threadId: 'a', state: 'OPEN' },
  { id: 'b-open', threadId: 'b', state: 'OPEN' },
  { id: 'a-merged', threadId: 'a', state: 'MERGED' },
  { id: 'b-closed', threadId: 'b', state: 'CLOSED' },
] as PullRequest[];

describe('PR index scope', () => {
  it('shows only the selected thread without changing ownership', () => {
    expect(visiblePullRequests(prs, true, 'a')).toEqual([prs[0]]);
    expect(visiblePullRequests(prs, false, 'a')).toEqual([prs[0], prs[2]]);
    expect(visiblePullRequests(prs, false, 'missing')).toEqual([]);
    expect(prs.map((pr) => pr.threadId)).toEqual(['a', 'b', 'a', 'b']);
  });
  it('combines all owners while preserving the Hide closed filter', () => {
    expect(visiblePullRequests(prs, true)).toEqual([prs[0], prs[1]]);
    expect(visiblePullRequests(prs, false)).toEqual(prs);
    expect(visiblePullRequests([], true)).toEqual([]);
  });
});
