// @vitest-environment jsdom
import { act, type ReactElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ProviderLimits, ProviderLimitsList } from '../src/types';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
if (typeof globalThis.ResizeObserver === 'undefined') {
  globalThis.ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
}

const listeners = new Map<string, Set<(event: { payload: unknown }) => void>>();

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn((event: string, cb: (payload: { payload: unknown }) => void) => {
    let set = listeners.get(event);
    if (!set) {
      set = new Set();
      listeners.set(event, set);
    }
    set.add(cb);
    return Promise.resolve(() => {
      set?.delete(cb);
    });
  }),
}));

vi.mock('../src/api', () => ({
  backend: vi.fn(),
}));

import { backend } from '../src/api';
import { rowsStore } from '../src/rows';
import {
  formatLimitReset,
  limitTone,
  overallLimitTone,
  refreshProviderLimits,
  resetProviderLimitsForTest,
  selectPrimaryLimits,
  shortWindowLabel,
  windowHeading,
} from '../src/providerLimits';
import { ProviderLimitsCard, ProviderLimitsInline, StatusLimitsWidget } from '../src/UsageLimits';

const NOW = Date.parse('2026-12-03T18:30:00Z');

const SAMPLE: ProviderLimits = {
  account: 'hosted',
  name: 'Hosted',
  signIn: 2,
  windows: [
    {
      id: 'five_hour',
      label: '5-hour',
      usedPercent: 28,
      remainingPercent: 72,
      resetsAt: '2026-12-03T21:42:00Z',
      windowSeconds: 18_000,
    },
    {
      id: 'seven_day',
      label: 'Weekly',
      usedPercent: 16,
      remainingPercent: 84,
      resetsAt: '2026-12-07T14:00:00Z',
      windowSeconds: 604_800,
    },
  ],
  checkedAt: '2026-12-03T18:30:00Z',
};

let roots: { root: Root; host: HTMLElement }[] = [];

async function mount(element: ReactElement): Promise<HTMLElement> {
  const host = document.createElement('div');
  document.body.appendChild(host);
  const root = createRoot(host);
  roots.push({ root, host });
  await act(async () => {
    root.render(element);
  });
  await settle();
  return host;
}

async function settle() {
  for (let i = 0; i < 6; i++) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

function mockLimits(answer: ProviderLimitsList | Error) {
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'provider_limits') {
      if (answer instanceof Error) throw answer;
      return answer;
    }
    return undefined;
  });
}

describe('providerLimits helpers', () => {
  it('classifies normal, warning (<=20%), and exhausted (0%) tones', () => {
    expect(limitTone(72)).toBe('ok');
    expect(limitTone(21)).toBe('ok');
    expect(limitTone(20)).toBe('warn');
    expect(limitTone(1)).toBe('warn');
    expect(limitTone(0)).toBe('exhausted');
    expect(overallLimitTone(SAMPLE.windows)).toBe('ok');
    expect(
      overallLimitTone([
        SAMPLE.windows[0],
        { ...SAMPLE.windows[1], usedPercent: 85, remainingPercent: 15 },
      ]),
    ).toBe('warn');
    expect(
      overallLimitTone([
        { ...SAMPLE.windows[0], usedPercent: 100, remainingPercent: 0 },
        SAMPLE.windows[1],
      ]),
    ).toBe('exhausted');
  });

  it('formats short labels, headings, and reset captions across time horizons', () => {
    expect(shortWindowLabel({ id: 'five_hour', label: '5-hour' })).toBe('5h');
    expect(shortWindowLabel({ id: 'seven_day', label: 'Weekly' })).toBe('7d');
    expect(shortWindowLabel({ id: 'monthly', label: 'Monthly' })).toBe('Mo');
    expect(windowHeading({ id: 'five_hour', label: '5-hour' })).toBe('5-hour limit');
    expect(windowHeading({ id: 'seven_day', label: 'Weekly limit' })).toBe('Weekly limit');

    expect(formatLimitReset(null, NOW, 'en-US')).toBeNull();
    expect(formatLimitReset('2026-12-03T18:29:00Z', NOW, 'en-US')).toBe('Resets soon');
    expect(formatLimitReset('2026-12-03T18:30:30Z', NOW, 'en-US')).toBe('Resets in <1m');
    expect(formatLimitReset('2026-12-03T19:12:00Z', NOW, 'en-US')).toBe('Resets in 42m');
    expect(formatLimitReset('2026-12-03T21:42:00Z', NOW, 'en-US')).toBe('Resets in 3h 12m');
    expect(formatLimitReset('2026-12-03T20:30:00Z', NOW, 'en-US')).toBe('Resets in 2h');
    expect(formatLimitReset('2026-12-07T14:00:00Z', NOW, 'en-US')).toMatch(/^Resets /);
    expect(formatLimitReset('2027-01-01T00:00:00Z', NOW, 'en-US')).toMatch(/^Resets /);
  });

  it('prefers the active thread account, otherwise chooses the tightest provider', () => {
    const other: ProviderLimits = {
      ...SAMPLE,
      account: 'other',
      name: 'Other',
      windows: [{ ...SAMPLE.windows[0], usedPercent: 90, remainingPercent: 10 }],
    };
    expect(selectPrimaryLimits([SAMPLE, other], 'hosted')?.account).toBe('hosted');
    expect(selectPrimaryLimits([SAMPLE, other], 'unmetered')?.account).toBe('other');
    expect(selectPrimaryLimits([], 'hosted')).toBeUndefined();
  });
});

describe('StatusLimitsWidget and ProviderLimitsCard', () => {
  beforeEach(() => {
    listeners.clear();
    vi.mocked(backend).mockReset();
    resetProviderLimitsForTest();
  });

  afterEach(async () => {
    for (const { root, host } of roots) {
      await act(async () => {
        root.unmount();
      });
      host.remove();
    }
    roots = [];
    resetProviderLimitsForTest();
  });

  it('hides completely for staff / signed-out / empty accounts and older daemons', async () => {
    mockLimits({ accounts: ['hosted'], limits: [] });
    const host = await mount(<StatusLimitsWidget openEndpoints={() => {}} />);
    expect(backend).toHaveBeenCalledWith('provider_limits', {});
    expect(host.textContent).toBe('');

    for (const entry of roots) {
      await act(async () => entry.root.unmount());
      entry.host.remove();
    }
    roots = [];
    resetProviderLimitsForTest();

    mockLimits(new Error('Unknown backend operation: provider_limits'));
    const older = await mount(<StatusLimitsWidget openEndpoints={() => {}} />);
    expect(backend).toHaveBeenCalledWith('provider_limits', {});
    expect(older.textContent).toBe('');
  });

  it('renders 5h and 7d bars, opens popover, refreshes, navigates, and never renders dollar amounts', async () => {
    mockLimits({ accounts: ['hosted'], limits: [SAMPLE] });
    const openEndpoints = vi.fn();
    const host = await mount(
      <StatusLimitsWidget activeAccount="hosted" openEndpoints={openEndpoints} nowOverride={NOW} />,
    );

    const chip = host.querySelector<HTMLButtonElement>('button.usage-limits-chip');
    expect(chip).not.toBeNull();
    expect(chip!.textContent).toContain('5h');
    expect(chip!.textContent).toContain('72%');
    expect(chip!.textContent).toContain('7d');
    expect(chip!.textContent).toContain('84%');
    expect(document.body.textContent).not.toContain('$');

    // Open popover
    await act(async () => {
      chip!.click();
    });
    await settle();
    expect(document.body.textContent).toContain('5-hour limit');
    expect(document.body.textContent).toContain('Weekly limit');
    expect(document.body.textContent).toContain('72% left');
    expect(document.body.textContent).toContain('84% left');
    expect(document.body.textContent).toContain('Resets in 3h 12m');
    expect(document.body.textContent).not.toContain('$');

    // Refresh button triggers provider_limits
    const callsBefore = vi.mocked(backend).mock.calls.length;
    const buttons = [
      ...document.body.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]'),
    ];
    const refreshBtn = buttons.find((button) => button.textContent?.includes('Refresh limits'));
    const manageBtn = buttons.find((button) => button.textContent?.includes('Manage providers'));
    expect(refreshBtn).toBeTruthy();
    expect(manageBtn).toBeTruthy();

    await act(async () => {
      refreshBtn!.click();
    });
    await settle();
    expect(vi.mocked(backend).mock.calls.length).toBeGreaterThan(callsBefore);

    // Manage providers closes popover and navigates
    await act(async () => {
      manageBtn!.click();
    });
    await settle();
    expect(openEndpoints).toHaveBeenCalledTimes(1);
    expect(document.body.querySelector('.usage-limits-menu')).toBeNull();
  });

  it('preserves last reading on transient errors for the same sign-in epoch and clears on sign-out or new sign-in', async () => {
    mockLimits({ accounts: ['hosted'], limits: [SAMPLE] });
    const host = await mount(<StatusLimitsWidget openEndpoints={() => {}} />);
    expect(host.querySelector('button.usage-limits-chip')).not.toBeNull();

    // Transient 503 for the SAME signIn epoch (2) keeps the pill steady without flicker.
    mockLimits({ accounts: ['hosted'], limits: [], transient: { hosted: 2 } });
    await act(async () => {
      await refreshProviderLimits();
    });
    expect(host.querySelector('button.usage-limits-chip')).not.toBeNull();

    // Transient error under a DIFFERENT signIn epoch (3) clears immediately (never bleeds accounts).
    mockLimits({ accounts: ['hosted'], limits: [], transient: { hosted: 3 } });
    await act(async () => {
      await refreshProviderLimits();
    });
    expect(host.textContent).toBe('');

    // Re-populate, then clear authoritatively on sign-out / staff empty response.
    mockLimits({ accounts: ['hosted'], limits: [{ ...SAMPLE, signIn: 3 }] });
    await act(async () => {
      await refreshProviderLimits();
    });
    expect(host.querySelector('button.usage-limits-chip')).not.toBeNull();

    mockLimits({ accounts: ['hosted'], limits: [] });
    await act(async () => {
      await refreshProviderLimits();
    });
    expect(host.textContent).toBe('');

    // Re-populate, then roll back to an older daemon without `provider_limits` -> clears cached meters.
    mockLimits({ accounts: ['hosted'], limits: [{ ...SAMPLE, signIn: 3 }] });
    await act(async () => {
      await refreshProviderLimits();
    });
    expect(host.querySelector('button.usage-limits-chip')).not.toBeNull();

    mockLimits(new Error('Unknown backend operation: provider_limits'));
    await act(async () => {
      await refreshProviderLimits();
    });
    expect(host.textContent).toBe('');
  });

  it('clears cached limits immediately on sign-in change while a request is pending and ignores stale responses', async () => {
    mockLimits({ accounts: ['hosted'], limits: [SAMPLE] });
    const host = await mount(<StatusLimitsWidget openEndpoints={() => {}} />);
    expect(host.querySelector('button.usage-limits-chip')?.textContent).toContain('72%');

    // Hold a slow in-flight read open for User A (`signIn: 2`).
    let resolveSlow!: (value: ProviderLimitsList) => void;
    let calls = 0;
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method !== 'provider_limits') return undefined;
      calls += 1;
      if (calls === 1) {
        return await new Promise<ProviderLimitsList>((resolve) => {
          resolveSlow = resolve;
        });
      }
      return {
        accounts: ['hosted'],
        limits: [
          {
            ...SAMPLE,
            signIn: 3,
            windows: [{ ...SAMPLE.windows[0], usedPercent: 5, remainingPercent: 95 }],
          },
        ],
      };
    });

    const slowRefresh = refreshProviderLimits();

    // Sign-out / account switch fires while `slowRefresh` is still pending ->
    // User A's meters clear immediately without waiting for network I/O.
    const signInHandlers = listeners.get('river-pilot-sign-in');
    expect(signInHandlers?.size).toBeGreaterThan(0);
    await act(async () => {
      for (const handler of signInHandlers!) {
        handler({ payload: { account: 'hosted', signIn: 3, ready: true } });
      }
    });
    expect(host.textContent).toBe('');

    // Resolving the stale pre-switch response with User A's 72% must NOT restore it;
    // the queued post-switch fetch populates User B's 95% cleanly instead.
    await act(async () => {
      resolveSlow({ accounts: ['hosted'], limits: [SAMPLE] });
      await slowRefresh;
    });
    await settle();
    expect(host.querySelector('button.usage-limits-chip')?.textContent).toContain('95%');
    expect(host.querySelector('button.usage-limits-chip')?.textContent).not.toContain('72%');
  });

  it('preserves cached limits, keeps open popover, and bounds fetches across repeated same-epoch OAuth token renewals', async () => {
    mockLimits({ accounts: ['hosted'], limits: [SAMPLE] });
    const host = await mount(<StatusLimitsWidget openEndpoints={() => {}} nowOverride={NOW} />);

    // Open the popover before renewal fires.
    const chip = host.querySelector<HTMLButtonElement>('button.usage-limits-chip');
    expect(chip).not.toBeNull();
    await act(async () => {
      chip!.click();
    });
    await settle();
    expect(document.body.querySelector('.usage-limits-menu')).not.toBeNull();

    // Repeated same-epoch ready OAuth renewals (e.g. a server repeatedly
    // returning 401 while refresh succeeds) must be a no-op: no extra
    // `provider_limits` loop, cached meters and open popover stay intact.
    const callsBeforeRenewal = vi.mocked(backend).mock.calls.length;
    const signInHandlers = listeners.get('river-pilot-sign-in');
    expect(signInHandlers?.size).toBeGreaterThan(0);
    await act(async () => {
      for (let i = 0; i < 3; i++) {
        for (const handler of signInHandlers!) {
          handler({ payload: { account: 'hosted', signIn: 2, ready: true } });
        }
      }
    });
    await settle();
    expect(vi.mocked(backend).mock.calls.length).toBe(callsBeforeRenewal);
    expect(host.querySelector('button.usage-limits-chip')?.textContent).toContain('72%');
    expect(document.body.querySelector('.usage-limits-menu')).not.toBeNull();

    // Even on cold start (no cached windows yet, e.g. initial 401 -> renewal -> 401),
    // repeated same-epoch renewals trigger at most one fetch, never spinning.
    resetProviderLimitsForTest();
    mockLimits({ accounts: ['hosted'], limits: [], transient: { hosted: 5 } });
    await mount(<StatusLimitsWidget openEndpoints={() => {}} nowOverride={NOW} />);
    const coldHandlers = listeners.get('river-pilot-sign-in');
    const callsBeforeColdRenewal = vi.mocked(backend).mock.calls.length;
    await act(async () => {
      for (let i = 0; i < 4; i++) {
        for (const handler of coldHandlers!) {
          handler({ payload: { account: 'hosted', signIn: 5, ready: true } });
        }
      }
    });
    await settle();
    expect(vi.mocked(backend).mock.calls.length).toBe(callsBeforeColdRenewal);

    // Sign-out / reauth (`ready: false`) clears cached meters and closes the popover immediately.
    mockLimits({ accounts: ['hosted'], limits: [SAMPLE] });
    await act(async () => {
      await refreshProviderLimits();
    });
    const reopen = host.querySelector<HTMLButtonElement>('button.usage-limits-chip');
    expect(reopen).not.toBeNull();
    await act(async () => {
      reopen!.click();
    });
    await settle();
    expect(document.body.querySelector('.usage-limits-menu')).not.toBeNull();
    mockLimits({ accounts: ['hosted'], limits: [] });
    await act(async () => {
      for (const handler of coldHandlers!) {
        handler({ payload: { account: 'hosted', signIn: 2, ready: false } });
      }
    });
    await settle();
    expect(host.textContent).toBe('');
    expect(document.body.querySelector('.usage-limits-menu')).toBeNull();
  });

  it('accepts fresh lower-epoch limits after daemon restart/reconnect following retire and revive', async () => {
    vi.useFakeTimers();
    try {
      // Pre-restart: sign-in was retired/revived in memory, raising epoch to 5.
      mockLimits({
        accounts: ['hosted'],
        limits: [{ ...SAMPLE, signIn: 5 }],
      });
      const host = await mount(<StatusLimitsWidget openEndpoints={() => {}} nowOverride={NOW} />);
      expect(host.querySelector('button.usage-limits-chip')?.textContent).toContain('72%');

      // Daemon restarts before token renewal, reopening the persisted epoch 2
      // with updated limits (45% left) and delivering a bootstrap `rowsStore.reset`.
      mockLimits({
        accounts: ['hosted'],
        limits: [
          {
            ...SAMPLE,
            signIn: 2,
            windows: [{ ...SAMPLE.windows[0], usedPercent: 55, remainingPercent: 45 }],
          },
        ],
      });
      await act(async () => {
        rowsStore.reset({ through: 1, entries: [] });
      });
      // Cache clears synchronously on reconnect before the debounced read fires.
      expect(host.textContent).toBe('');

      await act(async () => {
        vi.advanceTimersByTime(1_300);
      });
      await settle();
      expect(host.querySelector('button.usage-limits-chip')?.textContent).toContain('45%');

      // Subsequent same-epoch renewal at persisted epoch 2 stays a no-op.
      const callsAfterRestart = vi.mocked(backend).mock.calls.length;
      const handlers = listeners.get('river-pilot-sign-in');
      await act(async () => {
        for (const handler of handlers!) {
          handler({ payload: { account: 'hosted', signIn: 2, ready: true } });
        }
      });
      await settle();
      expect(vi.mocked(backend).mock.calls.length).toBe(callsAfterRestart);
    } finally {
      vi.useRealTimers();
    }
  });

  it('renders warning and exhausted states in ProviderLimitsCard and ProviderLimitsInline', async () => {
    const exhausted: ProviderLimits = {
      ...SAMPLE,
      windows: [
        {
          id: 'five_hour',
          label: '5-hour',
          usedPercent: 100,
          remainingPercent: 0,
          resetsAt: '2026-12-03T19:12:00Z',
          windowSeconds: 18_000,
        },
        {
          id: 'seven_day',
          label: 'Weekly',
          usedPercent: 85,
          remainingPercent: 15,
          resetsAt: '2026-12-07T14:00:00Z',
          windowSeconds: 604_800,
        },
      ],
    };

    const host = await mount(
      <>
        <ProviderLimitsInline limits={exhausted} />
        <ProviderLimitsCard limits={exhausted} nowOverride={NOW} />
      </>,
    );

    expect(host.textContent).toContain('5h 0% · 7d 15%');
    expect(host.textContent).toContain('Limit reached');
    expect(host.textContent).toContain('0% left');
    expect(host.textContent).toContain('15% left');
    expect(host.textContent).toContain('Resets in 42m');
    expect(host.textContent).not.toContain('$');
  });

  it('refreshes limits on RuntimeEvent status failed/idle, moves keyboard focus into popover, refreshes countdown on reopen, and clears stale anchor when limits disappear', async () => {
    vi.useFakeTimers();
    try {
      vi.setSystemTime(new Date('2026-12-03T18:30:00Z'));
      mockLimits({ accounts: ['hosted'], limits: [SAMPLE] });
      const host = await mount(<StatusLimitsWidget openEndpoints={() => {}} />);

      const chip = host.querySelector<HTMLButtonElement>('button.usage-limits-chip');
      expect(chip).not.toBeNull();

      // 1. Open popover -> keyboard focus moves onto first menuitem, countdown matches 18:30Z -> 21:42Z (3h 12m).
      await act(async () => {
        chip!.click();
      });
      await settle();
      expect(document.activeElement?.getAttribute('role')).toBe('menuitem');
      expect(document.body.textContent).toContain('Resets in 3h 12m');

      // 2. Close popover, advance wall clock by 2 hours, reopen WITHOUT nowOverride -> immediately shows 1h 12m (not stale 3h 12m).
      await act(async () => {
        chip!.click();
      });
      await settle();
      expect(document.body.querySelector('.usage-limits-menu')).toBeNull();

      vi.setSystemTime(new Date('2026-12-03T20:30:00Z'));
      await act(async () => {
        chip!.click();
      });
      await settle();
      expect(document.body.textContent).toContain('Resets in 1h 12m');

      // 3. Clearing limits while popover is open resets anchor so reappearing limits do NOT auto-reopen the popover.
      mockLimits({ accounts: ['hosted'], limits: [] });
      await act(async () => {
        await refreshProviderLimits();
      });
      expect(document.body.querySelector('.usage-limits-menu')).toBeNull();

      mockLimits({ accounts: ['hosted'], limits: [SAMPLE] });
      await act(async () => {
        await refreshProviderLimits();
      });
      expect(host.querySelector('button.usage-limits-chip')).not.toBeNull();
      expect(document.body.querySelector('.usage-limits-menu')).toBeNull();

      // 4. Local row-store updates (`river-pilot-rows` -> `rowsStore.apply`) with real non-empty
      //    local `host` IDs, while ignoring idle metadata patches, estimated usage, and remote peer events.
      await act(async () => {
        rowsStore.reset({
          through: 10,
          entries: [
            {
              seq: 10,
              tbl: 'threads',
              key: 't1',
              row: { body: { id: 't1', host: 'local-host', status: 'running' } },
            },
            {
              seq: 11,
              tbl: 'threads',
              key: 't-idle',
              row: { body: { id: 't-idle', host: 'local-host', status: 'idle', title: 'Initial' } },
            },
          ],
        });
      });
      // Drain the bootstrap `everything` refresh first.
      await act(async () => {
        vi.advanceTimersByTime(1_300);
      });
      await settle();

      // Unrelated edit on already-idle thread, estimated usage, and remote peer events must NOT trigger refreshes.
      const callsBeforeIgnored = vi.mocked(backend).mock.calls.length;
      await act(async () => {
        rowsStore.apply({
          through: 12,
          entries: [
            {
              seq: 12,
              tbl: 'threads',
              key: 't-idle',
              row: { body: { id: 't-idle', host: 'local-host', status: 'idle', title: 'Renamed' } },
            },
            {
              seq: 13,
              tbl: 'events',
              key: 'ev-est',
              thread: 't1',
              row: { body: { kind: 'usage', estimated: true } },
            },
          ],
        });
        rowsStore.peer({
          threadId: 't-remote',
          event: { kind: 'usage', threadId: 't-remote', estimated: false } as never,
        });
        rowsStore.peer({
          threadId: 't-remote',
          event: { kind: 'status', threadId: 't-remote', status: 'failed' } as never,
        });
        vi.advanceTimersByTime(1_300);
      });
      await settle();
      expect(vi.mocked(backend).mock.calls.length).toBe(callsBeforeIgnored);

      // Measured local `usage` (`estimated: false`) for a local thread with non-empty `host` triggers refresh.
      await act(async () => {
        rowsStore.apply({
          through: 14,
          entries: [
            {
              seq: 14,
              tbl: 'events',
              key: 'ev-real',
              thread: 't1',
              row: { body: { kind: 'usage', estimated: false } },
            },
          ],
        });
        vi.advanceTimersByTime(1_300);
      });
      await settle();
      const callsAfterUsage = vi.mocked(backend).mock.calls.length;
      expect(callsAfterUsage).toBeGreaterThan(callsBeforeIgnored);

      // Local thread transition `running -> failed` (e.g. quota refusal) triggers refresh.
      await act(async () => {
        rowsStore.apply({
          through: 15,
          entries: [
            {
              seq: 15,
              tbl: 'threads',
              key: 't1',
              row: { body: { id: 't1', host: 'local-host', status: 'failed' } },
            },
          ],
        });
        vi.advanceTimersByTime(1_300);
      });
      await settle();
      const callsAfterFailed = vi.mocked(backend).mock.calls.length;
      expect(callsAfterFailed).toBeGreaterThan(callsAfterUsage);

      // Local thread retry attempt triggers refresh.
      await act(async () => {
        rowsStore.apply({
          through: 16,
          entries: [
            {
              seq: 16,
              tbl: 'threads',
              key: 't1',
              row: {
                body: {
                  id: 't1',
                  host: 'local-host',
                  status: 'running',
                  retry: { attempt: 1, max: 3, delayMs: 2000, reason: 'rate limit' },
                },
              },
            },
          ],
        });
        vi.advanceTimersByTime(1_300);
      });
      await settle();
      const callsAfterRetry = vi.mocked(backend).mock.calls.length;
      expect(callsAfterRetry).toBeGreaterThan(callsAfterFailed);

      // Rate-limit / busy retries (`rateLimitedSince` set) must NOT spam `provider_limits`
      // polls into an already-throttled account, and existing meters stay intact.
      const callsBeforeRateLimitRetry = vi.mocked(backend).mock.calls.length;
      await act(async () => {
        rowsStore.apply({
          through: 17,
          entries: [
            {
              seq: 17,
              tbl: 'threads',
              key: 't1',
              row: {
                body: {
                  id: 't1',
                  host: 'local-host',
                  status: 'running',
                  retry: {
                    attempt: 2,
                    maxAttempts: 0,
                    retryAt: '2026-12-03T20:30:05Z',
                    reason: 'rate limited',
                    rateLimitedSince: '2026-12-03T20:30:00Z',
                    provider: 'Hosted',
                    busyScope: 'account',
                  },
                },
              },
            },
          ],
        });
        vi.advanceTimersByTime(1_300);
      });
      await settle();
      expect(vi.mocked(backend).mock.calls.length).toBe(callsBeforeRateLimitRetry);
      expect(host.querySelector('button.usage-limits-chip')?.textContent).toContain('72%');

      // When rate-limit backoff clears (`retry` removed while still `running`), refresh ONCE
      // so the 5h/7d meters catch up without going stale.
      await act(async () => {
        rowsStore.apply({
          through: 18,
          entries: [
            {
              seq: 18,
              tbl: 'threads',
              key: 't1',
              row: { body: { id: 't1', host: 'local-host', status: 'running', retry: null } },
            },
          ],
        });
        vi.advanceTimersByTime(1_300);
      });
      await settle();
      const callsAfterBackoffCleared = vi.mocked(backend).mock.calls.length;
      expect(callsAfterBackoffCleared).toBe(callsBeforeRateLimitRetry + 1);

      // Local thread transition `running -> idle` triggers refresh.
      await act(async () => {
        rowsStore.apply({
          through: 19,
          entries: [
            {
              seq: 19,
              tbl: 'threads',
              key: 't1',
              row: { body: { id: 't1', host: 'local-host', status: 'idle' } },
            },
          ],
        });
        vi.advanceTimersByTime(1_300);
      });
      await settle();
      expect(vi.mocked(backend).mock.calls.length).toBeGreaterThan(callsAfterBackoffCleared);
    } finally {
      vi.useRealTimers();
    }
  });

  it('renders independent shared and named pools even when unused readings match, suppresses mirrored primary pool only via explicit primaryPoolKey, supports pool-only snapshots, and schedules reset refreshes from named pools', async () => {
    const now = Date.parse('2026-12-12T00:00:00Z');

    // 1. Explicit `primaryPoolKey`: top-level `windows` mirrors `promo_tier`, so only the two named pools render.
    const host1 = await mount(
      <ProviderLimitsCard
        nowOverride={now}
        limits={{
          account: 'hosted',
          name: 'Hosted',
          signIn: 1,
          primaryPoolKey: 'promo_tier',
          windows: [
            {
              id: 'five_hour',
              label: '5-hour',
              usedPercent: 40,
              remainingPercent: 60,
              resetsAt: '2026-12-12T03:00:00Z',
            },
          ],
          pools: [
            {
              poolKey: 'promo_tier',
              label: 'Promo tier',
              models: ['vendor/model-a'],
              windows: [
                {
                  id: 'five_hour',
                  label: '5-hour',
                  usedPercent: 40,
                  remainingPercent: 60,
                  resetsAt: '2026-12-12T03:00:00Z',
                },
              ],
            },
            {
              poolKey: 'fast_tier',
              label: 'Fast models',
              models: ['vendor/model-b'],
              windows: [
                {
                  id: 'seven_day',
                  label: '7-day',
                  usedPercent: 100,
                  remainingPercent: 0,
                  resetsAt: '2026-12-18T00:00:00Z',
                },
              ],
            },
          ],
        }}
      />,
    );
    expect(host1.querySelectorAll('.provider-limits-pool')).toHaveLength(2);
    expect(host1.textContent).toContain('Promo tier');
    expect(host1.textContent).toContain('Fast models');
    expect(host1.textContent).not.toContain('Plan limits');
    expect(host1.textContent).not.toContain('$');
    expect(host1.querySelector('.provider-limits-card')?.getAttribute('data-tone')).toBe(
      'exhausted',
    );

    // Inline summary in collapsed Settings row escalates colour and explains the exhausted pool in title.
    const inlineHost = await mount(
      <ProviderLimitsInline
        limits={{
          account: 'hosted',
          name: 'Hosted',
          signIn: 1,
          primaryPoolKey: 'promo_tier',
          windows: [
            { id: 'five_hour', label: '5-hour', usedPercent: 40, remainingPercent: 60 },
          ],
          pools: [
            {
              poolKey: 'promo_tier',
              label: 'Promo tier',
              windows: [{ id: 'five_hour', label: '5-hour', usedPercent: 40, remainingPercent: 60 }],
            },
            {
              poolKey: 'fast_tier',
              label: 'Fast models',
              windows: [{ id: 'seven_day', label: '7-day', usedPercent: 100, remainingPercent: 0 }],
            },
          ],
        }}
      />,
    );
    const inlineBadge = inlineHost.querySelector('.provider-limits-inline');
    expect(inlineBadge?.getAttribute('data-tone')).toBe('exhausted');
    expect(inlineBadge?.getAttribute('title')).toContain('Fast models: 0% left');
    expect(inlineBadge?.getAttribute('title')).not.toContain('Promo tier');

    // 2. Independent shared pool + named pool with IDENTICAL unused 100% readings (no `primaryPoolKey`):
    //    MUST render BOTH `Plan limits` (neutral heading) and `Promo tier` without hiding top-level limits.
    const host2 = await mount(
      <ProviderLimitsCard
        nowOverride={now}
        limits={{
          account: 'hosted',
          name: 'Hosted',
          signIn: 1,
          windows: [
            {
              id: 'five_hour',
              label: '5-hour',
              usedPercent: 0,
              remainingPercent: 100,
              resetsAt: null,
            },
          ],
          pools: [
            {
              poolKey: 'promo_tier',
              label: 'Promo tier',
              windows: [
                {
                  id: 'five_hour',
                  label: '5-hour',
                  usedPercent: 0,
                  remainingPercent: 100,
                  resetsAt: null,
                },
              ],
            },
          ],
        }}
      />,
    );
    expect(host2.querySelectorAll('.provider-limits-pool')).toHaveLength(2);
    expect(host2.textContent).toContain('Plan limits');
    expect(host2.textContent).toContain('Promo tier');

    // 3. Pool-only snapshot (empty top-level `windows`), deduplicated `poolKey`, currency stripping,
    //    non-duplicate tooltip for primary pool + alert for secondary pool, and reset-timer refresh.
    vi.useFakeTimers();
    try {
      vi.setSystemTime(now);
      resetProviderLimitsForTest();
      mockLimits({
        accounts: ['hosted'],
        limits: [
          {
            account: 'hosted',
            name: 'Hosted',
            signIn: 2,
            windows: [],
            pools: [
              {
                poolKey: 'bad',
                label: '$10 pool',
                windows: [{ id: 'five_hour', label: '5-hour', usedPercent: 0, remainingPercent: 100 }],
              },
              {
                poolKey: 'good',
                label: 'Clean pool',
                windows: [
                  {
                    id: 'five_hour',
                    label: '5-hour',
                    usedPercent: 100,
                    remainingPercent: 0,
                    resetsAt: '2026-12-12T00:01:00Z',
                  },
                ],
              },
              {
                poolKey: 'second',
                label: 'Secondary pool',
                windows: [
                  {
                    id: 'seven_day',
                    label: '7-day',
                    usedPercent: 90,
                    remainingPercent: 10,
                  },
                ],
              },
              {
                poolKey: 'good',
                label: 'Duplicate pool ignored',
                windows: [{ id: 'five_hour', label: '5-hour', usedPercent: 0, remainingPercent: 100 }],
              },
            ],
          },
        ],
      });
      const host3 = await mount(
        <StatusLimitsWidget defaultOpen nowOverride={now} openEndpoints={() => {}} />,
      );
      await settle();
      expect(document.body.textContent).toContain('Clean pool');
      expect(document.body.textContent).not.toContain('$10 pool');
      expect(document.body.textContent).not.toContain('Duplicate pool ignored');
      const chip = host3.querySelector('button.usage-limits-chip');
      expect(chip?.getAttribute('data-tone')).toBe('exhausted');
      // Primary fallback pool (`Clean pool`) is already shown via `5-hour limit: 0% left`,
      // while the alerting secondary pool (`Secondary pool`) is appended without duplication.
      expect(chip?.getAttribute('title')).toContain('5-hour limit: 0% left');
      expect(chip?.getAttribute('title')).not.toContain('Clean pool: 0% left');
      expect(chip?.getAttribute('title')).toContain('Secondary pool: 10% left');

      // Advance past the named pool's reset timestamp (+2s buffer) -> triggers automatic refresh.
      const callsBeforeReset = vi.mocked(backend).mock.calls.length;
      await act(async () => {
        vi.advanceTimersByTime(63_000);
      });
      await settle();
      expect(vi.mocked(backend).mock.calls.length).toBeGreaterThan(callsBeforeReset);
    } finally {
      vi.useRealTimers();
    }
  });
});
