import { describe, expect, it } from 'vitest';
import { sidebarDrop } from '../src/sidebarDrop';

const warps = [{ top: 40, bottom: 104, warp: 'build' }];
const member = { top: 64, bottom: 102, warp: 'build' };

describe('sidebar drop targets', () => {
  it('appends on a warp header from either side of the group', () => {
    expect(sidebarDrop(50, null, [member], warps)).toEqual({ to: 1, warp: 'build' });
    expect(
      sidebarDrop(50, 'other', [{ top: 0, bottom: 38, warp: 'other' }, member], warps),
    ).toEqual({ to: 2, warp: 'build' });
  });

  it('inserts after a row in its lower half without crossing its bottom edge', () => {
    expect(sidebarDrop(90, null, [member], warps)).toEqual({ to: 1, warp: 'build' });
  });

  it('allows an explicit insertion before a row in its upper half', () => {
    expect(sidebarDrop(70, null, [member], warps)).toEqual({ to: 0, warp: 'build' });
  });

  it('appends header drops after every member, not just the first', () => {
    expect(
      sidebarDrop(
        50,
        null,
        [member, { top: 103, bottom: 141, warp: 'build' }],
        [{ top: 40, bottom: 143, warp: 'build' }],
      ),
    ).toEqual({ to: 2, warp: 'build' });
  });

  it('keeps reordering within a warp positional, including its header', () => {
    expect(sidebarDrop(50, 'build', [member], warps)).toEqual({ to: 0, warp: 'build' });
  });

  it('supports empty warps and ungrouping outside their bounds', () => {
    expect(sidebarDrop(50, null, [], warps)).toEqual({ to: 0, warp: 'build' });
    expect(sidebarDrop(120, 'build', [member], warps)).toEqual({ to: 1, warp: null });
  });
});
