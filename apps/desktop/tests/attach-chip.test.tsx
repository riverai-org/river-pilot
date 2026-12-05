// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useDelayedFlag } from '../src/hooks';
import {
  chipView,
  formatGap,
  GAP_NOTICE_MS,
  IN_SYNC_MS,
  IN_SYNC_QUIET_MS,
  linkState,
  RECONNECT_GRACE_MS,
  slowLink,
  type AttachState,
} from '../src/HostChip';

const T0 = Date.parse('2026-11-01T02:00:00Z');
const at = (ms: number) => new Date(T0 + ms).toISOString();

describe('status-bar chip debounce', () => {
  it('is quiet for a blip shorter than the grace', () => {
    const attach: AttachState = {
      state: 'reconnecting',
      host: 'vm-ada',
      since: at(0),
      attempts: 1,
      error: 'the session ended',
    };
    expect(chipView({ attach, now: T0 + RECONNECT_GRACE_MS - 1, slow: false })).toEqual({
      kind: 'live',
      host: 'vm-ada',
      slow: false,
    });
    expect(chipView({ attach, now: T0 + RECONNECT_GRACE_MS, slow: false })).toMatchObject({
      kind: 'reconnecting',
    });
  });

  it('says what the daemon starting waits for, however long the wait', () => {
    const waiting = 'Waiting for the previous River Pilot daemon (pid 4242) to exit';
    const down: AttachState = {
      state: 'reconnecting',
      host: 'vm-ada',
      since: at(0),
      attempts: 40,
      error: 'x',
    };
    for (const now of [T0, T0 + RECONNECT_GRACE_MS, T0 + 60 * 60_000]) {
      expect(chipView({ attach: down, now, slow: false, waiting })).toEqual({
        kind: 'waiting',
        host: 'vm-ada',
        waiting,
      });
    }
    const connecting: AttachState = { state: 'connecting', host: 'vm-ada', attempts: 1 };
    expect(chipView({ attach: connecting, now: T0, slow: false, waiting })).toMatchObject({
      kind: 'waiting',
      waiting,
    });
    // Once connected, the wait is over whatever was last read.
    const connected: AttachState = { state: 'connected', host: 'vm-ada' };
    expect(chipView({ attach: connected, now: T0, slow: false, waiting })).toMatchObject({
      kind: 'live',
    });
    expect(chipView({ attach: connecting, now: T0, slow: false, waiting: null })).toMatchObject({
      kind: 'connecting',
    });
  });

  it('calls a long outage offline', () => {
    const attach: AttachState = {
      state: 'reconnecting',
      host: 'vm-ada',
      since: at(0),
      attempts: 40,
      error: 'x',
    };
    expect(chipView({ attach, now: T0 + 5 * 60_000, slow: false })).toMatchObject({
      kind: 'offline',
    });
  });

  it('says syncing for every catch-up, and behind only after a long gap', () => {
    const attach: AttachState = {
      state: 'connected',
      host: 'vm-ada',
      syncing: { phase: 'catching_up' },
      gapSince: at(0),
    };
    expect(chipView({ attach, now: T0 + 3_000, slow: false })).toMatchObject({
      kind: 'syncing',
      behindMs: undefined,
    });
    expect(chipView({ attach, now: T0 + GAP_NOTICE_MS, slow: false })).toMatchObject({
      kind: 'syncing',
      behindMs: GAP_NOTICE_MS,
    });
    const restarted: AttachState = {
      state: 'connected',
      host: 'vm-ada',
      syncing: { phase: 'catching_up' },
    };
    expect(chipView({ attach: restarted, now: T0, slow: false })).toMatchObject({
      kind: 'syncing',
    });
  });

  it('keeps showing a slow link while it catches up', () => {
    const attach: AttachState = {
      state: 'connected',
      host: 'vm',
      rttMs: 2_001,
      samples: [2_001, 2_002, 2_004],
      syncing: { phase: 'catching_up' },
    };
    expect(chipView({ attach, now: T0, slow: true })).toMatchObject({
      kind: 'syncing',
      rttMs: 2_004,
    });
    expect(chipView({ attach, now: T0, slow: false })).toMatchObject({
      kind: 'syncing',
      rttMs: undefined,
    });
  });

  it('shows syncing progress while a catch-up with changes is applied, whatever the gap', () => {
    const attach: AttachState = {
      state: 'connected',
      host: 'vm-ada',
      syncing: { phase: 'applying', done: 3, total: 7 },
      gapSince: at(0),
    };
    expect(chipView({ attach, now: T0 + 1_000, slow: false })).toEqual({
      kind: 'syncing',
      host: 'vm-ada',
      behindMs: undefined,
      done: 3,
      total: 7,
    });
  });

  it('confirms "in sync · N" briefly only when something changed', () => {
    const attach: AttachState = { state: 'connected', host: 'vm-ada', rttMs: 40 };
    const changed = { at: T0, changes: 12, gapMs: 5_000 };
    expect(chipView({ attach, now: T0 + 100, synced: changed, slow: false })).toEqual({
      kind: 'inSync',
      host: 'vm-ada',
      changes: 12,
    });
    expect(chipView({ attach, now: T0 + IN_SYNC_MS, synced: changed, slow: false })).toMatchObject({
      kind: 'live',
      rttMs: 40,
    });
    const nothing = { at: T0, changes: 0, gapMs: 5_000 };
    expect(chipView({ attach, now: T0 + 100, synced: nothing, slow: false })).toMatchObject({
      kind: 'live',
    });
    const quietAfterLongGap = { at: T0, changes: 0, gapMs: GAP_NOTICE_MS };
    expect(
      chipView({ attach, now: T0 + 100, synced: quietAfterLongGap, slow: false }),
    ).toMatchObject({ kind: 'inSync', changes: 0 });
    expect(
      chipView({ attach, now: T0 + IN_SYNC_QUIET_MS, synced: quietAfterLongGap, slow: false }),
    ).toMatchObject({ kind: 'live' });
  });

  it('marks the link slow only after three bad samples and clears after three good ones', () => {
    expect(slowLink(false, [500, 600])).toBe(false);
    expect(slowLink(false, [100, 500, 600, 700])).toBe(true);
    expect(slowLink(true, [700, 300, 200])).toBe(true);
    expect(slowLink(true, [200, 100, 150])).toBe(false);
    expect(slowLink(false, [500, 100, 600])).toBe(false);
  });

  it('formats gaps in the coarsest honest unit', () => {
    expect(formatGap(4_000)).toBe('4 s');
    expect(formatGap(125_000)).toBe('2 m');
    expect(formatGap(8 * 3_600_000)).toBe('8 h');
    expect(formatGap(3 * 86_400_000)).toBe('3 d');
  });
});

let container: HTMLDivElement;
let root: Root;
let shown = false;

function Probe({ active }: { active: boolean }) {
  shown = useDelayedFlag(active, 300);
  return null;
}

beforeEach(() => {
  vi.useFakeTimers();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
});

it('shows only after the delay and starts over for every active period', async () => {
  await act(async () => root.render(<Probe active />));
  expect(shown).toBe(false);
  await act(async () => void vi.advanceTimersByTime(300));
  expect(shown).toBe(true);
  await act(async () => root.render(<Probe active={false} />));
  expect(shown).toBe(false);
  await act(async () => root.render(<Probe active />));
  expect(shown).toBe(false);
  await act(async () => void vi.advanceTimersByTime(299));
  expect(shown).toBe(false);
  await act(async () => void vi.advanceTimersByTime(1));
  expect(shown).toBe(true);
});

it('says events are paused while only the data connection is down', () => {
  expect(
    chipView({
      attach: { state: 'connected', host: 'vm', rttMs: 40, data: 'down' },
      now: Date.now(),
      slow: false,
    }),
  ).toEqual({ kind: 'eventsPaused', host: 'vm' });
});

it('says the owner is not responding while a connection is quiet, and clears when it answers', () => {
  const quiet: AttachState = {
    state: 'connected',
    host: 'vm',
    rttMs: 40,
    data: 'up',
    quietSince: at(0),
  };
  expect(chipView({ attach: quiet, now: T0 + 7_000, slow: false })).toEqual({
    kind: 'quiet',
    host: 'vm',
    since: at(0),
  });
  expect(
    chipView({ attach: { ...quiet, quietSince: null }, now: T0 + 8_000, slow: false }),
  ).toEqual({ kind: 'live', host: 'vm', rttMs: 40, slow: false });
});

it('keeps the quiet time when the silent data connection drops', () => {
  expect(
    chipView({
      attach: { state: 'connected', host: 'vm', data: 'down', quietSince: at(0) },
      now: T0 + 20_000,
      slow: false,
    }),
  ).toEqual({ kind: 'eventsPaused', host: 'vm', since: at(0) });
});

it("reads a peer's data connection and quiet time from its hosts entry", () => {
  expect(
    linkState({
      name: 'vm',
      state: 'connected',
      rttMs: 40,
      synced: true,
      data: 'down',
      quietSince: at(0),
    }),
  ).toMatchObject({ state: 'connected', host: 'vm', data: 'down', quietSince: at(0) });
});
