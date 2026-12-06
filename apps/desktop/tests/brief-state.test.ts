// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import {
  briefArchived,
  briefUnread,
  resetBriefStateForTest,
  setBriefState,
  setBriefStates,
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

it('falls back to localStorage for both legacy pre-rename and River Pilot unknown-operation refusals and survives reloads and repeated toggles', async () => {
  for (const prefix of ['Unknown LegacyDaemon operation', 'Unknown River Pilot operation']) {
    localStorage.clear();
    resetBriefStateForTest();
    const legacy = {
      id: `b-${prefix}`,
      threadId: 'peer-thread',
      host: 'eda-host',
      unread: undefined,
      archived: undefined,
      revision: 1,
      at: '2026-12-04T10:00:00Z',
    };
    vi.mocked(workflow).mockRejectedValue(new Error(`${prefix}: set_brief_state`));

    await setBriefState(legacy, { archived: true });
    expect(briefArchived(legacy)).toBe(true);
    expect(briefUnread(legacy)).toBe(false);

    await setBriefState(legacy, { unread: true });
    expect(briefArchived(legacy)).toBe(true);
    expect(briefUnread(legacy)).toBe(true);

    // Simulate a window reload: clear in-memory caches while keeping localStorage.
    resetBriefStateForTest();
    expect(briefArchived(legacy)).toBe(true);
    expect(briefUnread(legacy)).toBe(true);

    // Follow-up toggles (Unarchive + Mark read) update the fallback cleanly.
    await setBriefState(legacy, { archived: false });
    await setBriefState(legacy, { unread: false });
    resetBriefStateForTest();
    expect(briefArchived(legacy)).toBe(false);
    expect(briefUnread(legacy)).toBe(false);
  }
});

it('batches 150+ multi-host updates in one set_brief_states RPC and handles mixed updated/unsupported/failed results', async () => {
  const briefs = Array.from({ length: 155 }, (_, i) => ({
    id: `b-${i}`,
    threadId: `t-${i % 6}`,
    host: i < 60 ? 'host-a' : i < 120 ? 'vm-dev' : 'eda-host',
    unread: false,
    archived: false,
    revision: 1,
    at: '2026-12-04T10:00:00Z',
  }));
  vi.mocked(workflow).mockResolvedValueOnce({
    updated: briefs.slice(0, 120).map((b) => ({ id: b.id, unread: false, archived: true })),
    unsupported: briefs.slice(120, 150).map((b) => b.id),
    failed: briefs.slice(150).map((b) => ({ id: b.id, error: 'host offline' })),
  });
  const setItemSpy = vi.spyOn(Storage.prototype, 'setItem');

  const promise = setBriefStates(briefs, { archived: true });
  // All 155 briefs update optimistically before the RPC settles.
  for (const brief of briefs) expect(briefArchived(brief)).toBe(true);

  await expect(promise).rejects.toThrow("Couldn't update 5 briefs: host offline");
  expect(workflow).toHaveBeenCalledTimes(1);
  expect(workflow).toHaveBeenCalledWith(
    '',
    'set_brief_states',
    expect.objectContaining({
      updates: expect.arrayContaining([
        expect.objectContaining({ id: 'b-0', threadId: 't-0', archived: true }),
        expect.objectContaining({ id: 'b-60', threadId: 't-0', host: 'vm-dev', archived: true }),
        expect.objectContaining({ id: 'b-120', threadId: 't-0', host: 'eda-host', archived: true }),
      ]),
    }),
  );
  // Local host omits redundant `host` field.
  const sentUpdates = (
    vi.mocked(workflow).mock.calls[0][2] as { updates: Array<{ id: string; host?: string }> }
  ).updates;
  expect(sentUpdates[0].host).toBeUndefined();
  expect(sentUpdates[60].host).toBe('vm-dev');

  // All 30 unsupported legacy-peer briefs persisted in ONE localStorage write and survive reload.
  expect(setItemSpy).toHaveBeenCalledTimes(1);
  setItemSpy.mockRestore();
  resetBriefStateForTest();
  expect(briefArchived(briefs[120])).toBe(true);
  expect(briefArchived(briefs[149])).toBe(true);
  // Failed briefs reverted cleanly instead of sticking.
  expect(briefArchived(briefs[150])).toBe(false);
  expect(briefArchived(briefs[154])).toBe(false);
});

it('falls back per host with short-circuit for legacy daemons and bounded concurrency for pre-batch River Pilot', async () => {
  const legacyBriefs = Array.from({ length: 100 }, (_, i) => ({
    id: `legacy-${i}`,
    threadId: `tb-${i % 4}`,
    host: 'eda-legacy',
    unread: undefined,
    archived: undefined,
  }));
  const riverBriefs = Array.from({ length: 50 }, (_, i) => ({
    id: `rp-${i}`,
    threadId: `tr-${i % 4}`,
    host: 'vm-upgraded',
    unread: false,
    archived: false,
  }));
  let inFlight = 0;
  let maxInFlight = 0;
  let legacyCalls = 0;
  vi.mocked(workflow).mockImplementation(async (_thread, op, input) => {
    if (op === 'set_brief_states') {
      throw new Error('Unknown LegacyDaemon operation: set_brief_states');
    }
    const payload = input as { id: string; host?: string };
    if (payload.host === 'eda-legacy') {
      legacyCalls++;
      throw new Error('Unknown LegacyDaemon operation: set_brief_state');
    }
    inFlight++;
    maxInFlight = Math.max(maxInFlight, inFlight);
    await new Promise((resolve) => setTimeout(resolve, 1));
    inFlight--;
    return {};
  });
  const setItemSpy = vi.spyOn(Storage.prototype, 'setItem');

  await setBriefStates([...legacyBriefs, ...riverBriefs], { unread: true });

  // Legacy host short-circuited after 1 probe instead of 100 doomed RPCs.
  expect(legacyCalls).toBe(1);
  // Pre-batch River Pilot host completed all 50 with bounded concurrency (<= 8).
  expect(maxInFlight).toBeGreaterThan(1);
  expect(maxInFlight).toBeLessThanOrEqual(8);
  // All 100 legacy briefs saved to localStorage in ONE write and survive reload.
  expect(setItemSpy).toHaveBeenCalledTimes(1);
  setItemSpy.mockRestore();
  resetBriefStateForTest();
  for (const brief of legacyBriefs) expect(briefUnread(brief)).toBe(true);
});

it('serializes overlapping bulk and single writes so newer user intent always wins', async () => {
  const bulkGate = deferred();
  const singleGate = deferred();
  const ops: string[] = [];
  vi.mocked(workflow).mockImplementation((_thread, op) => {
    ops.push(op);
    return op === 'set_brief_states' ? bulkGate.promise : singleGate.promise;
  });

  const b1 = { id: 'b1', threadId: 't1', unread: false, archived: false };
  const b2 = { id: 'b2', threadId: 't1', unread: false, archived: false };

  const pBulk = setBriefStates([b1, b2], { archived: true });
  expect(briefArchived(b1)).toBe(true);
  expect(briefArchived(b2)).toBe(true);

  const pSingle = setBriefState(b1, { archived: false });
  expect(briefArchived(b1)).toBe(false);
  expect(briefArchived(b2)).toBe(true);
  // Single write waits behind the in-flight bulk write.
  expect(ops).toEqual(['set_brief_states']);

  bulkGate.resolve({
    updated: [
      { id: 'b1', archived: true },
      { id: 'b2', archived: true },
    ],
    unsupported: [],
    failed: [],
  });
  await pBulk;
  await Promise.resolve();
  expect(ops).toEqual(['set_brief_states', 'set_brief_state']);
  // Bulk settling must not overwrite the newer single Unarchive intent for b1.
  expect(briefArchived({ ...b1, archived: true })).toBe(false);

  singleGate.resolve({});
  await pSingle;
  expect(briefArchived({ ...b1, archived: false })).toBe(false);
});

it('does not short-circuit missing-host briefs into localStorage when another missing-host brief hits an older daemon', async () => {
  const remoteNoHost = { id: 'b-remote', threadId: 't-remote', unread: undefined, archived: undefined };
  const localNoHost = { id: 'b-local', threadId: 't-local', unread: false, archived: false };
  const called: string[] = [];
  vi.mocked(workflow).mockImplementation(async (threadId, op) => {
    if (op === 'set_brief_states') {
      throw new Error('Unknown River Pilot operation: set_brief_states');
    }
    called.push(threadId);
    if (threadId === 't-remote') {
      throw new Error('Unknown LegacyDaemon operation: set_brief_state');
    }
    return {};
  });

  await setBriefStates([remoteNoHost, localNoHost], { archived: true });
  expect(called).toEqual(['t-remote', 't-local']);
  // Remote brief fell back to localStorage; local brief was confirmed by daemon and not written to fallback.
  const stored = JSON.parse(localStorage.getItem('river-pilot-brief-state:host-a') ?? '{}') as Record<
    string,
    unknown
  >;
  expect(Object.keys(stored)).toEqual(['b-remote']);
});
