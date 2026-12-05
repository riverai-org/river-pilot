import { describe, expect, it } from 'vitest';
import { threadCwd, type WorkspaceListing } from '../src/NewThread';

const a = { root: '/repos/a', name: 'a' };
const b = { root: '/repos/b', name: 'b' };
const worktree = (path: string) => ({
  path,
  branch: 'main',
  head: null,
  primary: false,
  owner: null,
});
const listing = (root: string, paths: string[], gitless = false): WorkspaceListing => ({
  root,
  worktrees: paths.map(worktree),
  gitless,
});

describe('new thread workspace', () => {
  it("never creates in the previous project's checkout while the new project's lookup is pending", () => {
    const aListing = listing(a.root, ['/repos/a-feature']);
    expect(threadCwd(a, aListing, '/repos/a-feature')).toBe('/repos/a-feature');
    expect(threadCwd(b, aListing, '/repos/a-feature')).toBeUndefined();
    expect(threadCwd(b, aListing, 'new')).toBeUndefined();
  });

  it('uses only checkouts listed for the current project once its lookup lands', () => {
    const bListing = listing(b.root, ['/repos/b-fix']);
    expect(threadCwd(b, bListing, '/repos/a-feature')).toBeUndefined();
    expect(threadCwd(b, bListing, '/repos/b-fix')).toBe('/repos/b-fix');
    expect(threadCwd(b, bListing, 'new')).toBe(b.root);
    expect(threadCwd(b, listing(b.root, [], true), '/repos/a-feature')).toBe(b.root);
  });
});
