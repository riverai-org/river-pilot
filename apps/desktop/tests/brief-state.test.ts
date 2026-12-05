// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import {
  briefArchived,
  briefUnread,
  resetBriefStateForTest,
  setBriefState,
} from '../src/briefState';
import { setHostsForTest } from '../src/hosts';

vi.mock('../src/api', () => ({
  workflow: vi.fn(async () => ({})),
  isLinkError: () => false,
}));

function deferred<T = unknown>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

beforeEach(() => {
  localStorage.clear();
  setHostsForTest({ self: { id: 'host-a', name: 'local' }, hosts: [] });
  resetBriefStateForTest();
  vi.mocked(workflow).mockReset();
});

afterEach(() => {
  resetBriefStateForTest();
});

it('serializes overlapping writes per brief so latest intent always wins', async () => {
  const first = deferred();
  const second = deferred();
  const calls: Array<{ unread?: boolean; archived?: boolean }> = [];
  vi.mocked(workflow).mockImplementation((_thread, _op, input) => {
    const payload = input as { unread?: boolean; archived?: boolean };
    calls.push(payload);
    return calls.length === 1 ? first.promise : second.promise;
  });

  const brief = { id: 'b1', threadId: 't1', unread: true, archived: false };
  // Auto-mark-read followed immediately by user clicking Mark unread.
  const p1 = setBriefState(brief, { unread: false });
  expect(briefUnread(brief)).toBe(false);
  const p2 = setBriefState(brief, { unread: true });
  expect(briefUnread(brief)).toBe(true);
  // Second write waits in the per-brief queue until first settles.
  expect(calls).toHaveLength(1);

  first.resolve({});
  await p1;
  // First write settled; flush a microtask for the queued second write to dispatch.
  await Promise.resolve();
  expect(briefUnread(brief)).toBe(true);
  expect(calls).toHaveLength(2);
  expect(calls[1]).toEqual({ id: 'b1', unread: true });

  second.resolve({});
  await p2;
  expect(briefUnread({ ...brief, unread: true })).toBe(true);
});

it('reverts a failed write to confirmed state without leaving an earlier pending value stuck', async () => {
  const first = deferred();
  const second = deferred();
  let call = 0;
  vi.mocked(workflow).mockImplementation(() => {
    call++;
    return call === 1 ? first.promise : second.promise;
  });

  const brief = { id: 'b2', threadId: 't1', unread: false, archived: false };
  const p1 = setBriefState(brief, { unread: true });
  const p2 = setBriefState(brief, { archived: true });

  first.resolve({});
  await p1;
  // Simulated daemon state now has unread=true, archived=false.
  const afterFirst = { ...brief, unread: true, archived: false };
  expect(briefUnread(afterFirst)).toBe(true);
  expect(briefArchived(afterFirst)).toBe(true);

  second.reject(new Error('network error'));
  await expect(p2).rejects.toThrow('network error');

  // Archived reverts to false, and later daemon updates to unread are NOT shadowed by stale pending state.
  expect(briefArchived(afterFirst)).toBe(false);
  expect(briefUnread({ ...afterFirst, unread: false })).toBe(false);
});

it('retires legacy localStorage fallback once the owner daemon upgrades', async () => {
  const legacyBrief = { id: 'b3', threadId: 'peer-thread', unread: undefined, archived: undefined };
  vi.mocked(workflow).mockRejectedValueOnce(
    new Error('Unknown River Pilot operation: set_brief_state'),
  );
  await setBriefState(legacyBrief, { unread: true, archived: true });
  expect(briefUnread(legacyBrief)).toBe(true);
  expect(briefArchived(legacyBrief)).toBe(true);

  // Once the owner upgrades and returns explicit daemon fields, daemon state wins immediately.
  const upgradedBrief = { id: 'b3', threadId: 'peer-thread', unread: false, archived: false };
  expect(briefUnread(upgradedBrief)).toBe(false);
  expect(briefArchived(upgradedBrief)).toBe(false);

  // A successful set_brief_state on the upgraded daemon clears the stale fallback entry.
  vi.mocked(workflow).mockResolvedValueOnce({});
  await setBriefState(upgradedBrief, { unread: false, archived: false });
  expect(localStorage.getItem('river-pilot-brief-state:host-a')).toBeNull();
});

it('honors local fallback when a rolled-back daemon still returns persisted flags and permanently retires it after upgrade or revision', async () => {
  const rolledBack = {
    id: 'b4',
    threadId: 'peer-thread',
    unread: true,
    archived: true,
    revision: 1,
    at: '2026-12-04T10:00:00Z',
  };
  vi.mocked(workflow).mockRejectedValueOnce(
    new Error('Unknown River Pilot operation: set_brief_state'),
  );
  await setBriefState(rolledBack, { unread: false, archived: false });
  // Daemon still returns the persisted pre-rollback flags; local fallback overrides them cleanly.
  expect(briefUnread(rolledBack)).toBe(false);
  expect(briefArchived(rolledBack)).toBe(false);

  // Scenario 1: After upgrade, an agent revises the brief (`revision: 2`, `unread: true`).
  // Even though `unread` is still `true` (matching pre-rollback baseline), the revision change
  // permanently retires the unread fallback so new content shows up as Unread.
  const revised = { ...rolledBack, revision: 2, at: '2026-12-04T11:00:00Z', unread: true };
  expect(briefUnread(revised)).toBe(true);
  // Even if viewed against the old metadata again, the retired unread fallback never re-activates.
  expect(briefUnread(rolledBack)).toBe(true);

  // Scenario 2: Re-seed fallback under rollback, then observe daemon flag changing away from
  // baseline (`false`) and later returning to baseline (`true`) — must permanently retire on
  // divergence so returning to `true` is NOT masked back to `false`.
  vi.mocked(workflow).mockRejectedValueOnce(
    new Error('Unknown River Pilot operation: set_brief_state'),
  );
  await setBriefState(rolledBack, { unread: false });
  expect(briefUnread(rolledBack)).toBe(false);
  expect(briefUnread({ ...rolledBack, unread: false })).toBe(false);
  expect(briefUnread({ ...rolledBack, unread: true })).toBe(true);

  // Scenario 3: An archive-only successful `set_brief_state` proves the owner upgraded and
  // retires the entire fallback entry for the brief (including any stale unread fallback).
  vi.mocked(workflow).mockRejectedValueOnce(
    new Error('Unknown River Pilot operation: set_brief_state'),
  );
  await setBriefState(rolledBack, { unread: false, archived: false });
  expect(briefUnread(rolledBack)).toBe(false);
  vi.mocked(workflow).mockResolvedValueOnce({});
  await setBriefState(rolledBack, { archived: true });
  expect(localStorage.getItem('river-pilot-brief-state:host-a')).toBeNull();
  expect(briefUnread(rolledBack)).toBe(true);
});

it('caches parsed fallback storage in memory instead of calling localStorage.getItem per brief', () => {
  const entries: Record<string, { unread?: boolean; archived?: boolean }> = {};
  for (let i = 0; i < 200; i++) entries[`b-${i}`] = { unread: i % 2 === 0, archived: false };
  localStorage.setItem('river-pilot-brief-state:host-a', JSON.stringify(entries));
  const spy = vi.spyOn(Storage.prototype, 'getItem');

  for (let i = 0; i < 200; i++) {
    const brief = { id: `b-${i}`, threadId: 't1', unread: undefined, archived: undefined };
    expect(briefUnread(brief)).toBe(i % 2 === 0);
    expect(briefArchived(brief)).toBe(false);
  }
  expect(spy).toHaveBeenCalledTimes(1);
  spy.mockRestore();
});
