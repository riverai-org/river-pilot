// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { AttachState } from '../src/HostChip';
import { hostsSnapshot, isHostRefusal, setHostsForTest } from '../src/hosts';
import { OfflineHosts } from '../src/OfflineHosts';
import { StatusBar } from '../src/StatusBar';
import { ThreadNotice } from '../src/ThreadNotice';
import { shouldStartupPrefetch } from '../src/transcripts';
import type { Config, Thread } from '../src/types';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../src/api', () => ({ backend: vi.fn(), workflow: vi.fn(), act: vi.fn() }));

let container: HTMLDivElement;
let root: Root;

const threads = [
  { id: 'a', host: 'mac', status: 'running', placement: 'active' },
  { id: 'c', host: 'vm', status: 'idle', placement: 'active' },
] as Thread[];

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [{ id: 'vm', name: 'vm-1', state: 'connected', rttMs: 41, synced: true }],
    config: { defaultHost: '', hosts: [{ name: 'vm-1', workspace: '/home/sam', command: [] }] },
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

function renderBar(attach: AttachState = { state: 'local' }) {
  act(() =>
    root.render(
      <StatusBar
        attach={attach}
        refreshAll={vi.fn()}
        openHosts={vi.fn()}
        threads={threads}
        config={{} as Config}
        home=""
        fail={vi.fn()}
        openEndpoints={vi.fn()}
      />,
    ),
  );
}

const chip = () => container.querySelector<HTMLButtonElement>('button[aria-label="Connection"]')!;
const popover = () => document.querySelector<HTMLElement>('[role="menu"][aria-label="Hosts"]');
const hostRows = () =>
  [...(popover()?.querySelectorAll('.hosts-block tbody tr') ?? [])].map((row) =>
    [...row.children].map((cell) => cell.textContent),
  );

it("opens the Status board's host table from the status-bar host, and closes on Escape", () => {
  renderBar();
  act(() => chip().click());
  expect(chip().getAttribute('aria-expanded')).toBe('true');
  expect(hostRows()).toEqual([
    ['studio-mini', 'localhost', '1', '0', '0', '1'],
    ['vm-1', '41 ms', '0', '1', '0', '1'],
  ]);
  expect(popover()!.querySelector('.section-heading')).toBeNull();
  expect(popover()!.contains(document.activeElement)).toBe(true);

  act(() => {
    document.activeElement!.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }),
    );
  });
  expect(popover()).toBeNull();
  expect(document.activeElement).toBe(chip());
});

it('leaves focus alone when it had already left the popover, so an unpinned bar can hide', () => {
  renderBar();
  act(() => chip().click());
  act(() => (document.activeElement as HTMLElement).blur());
  act(() => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  });
  expect(popover()).toBeNull();
  expect(document.activeElement).toBe(document.body);
});

it('closes on a second click of the host and on a click outside it', () => {
  renderBar();
  act(() => chip().click());
  expect(popover()).not.toBeNull();
  act(() => chip().click());
  expect(popover()).toBeNull();

  act(() => chip().click());
  expect(popover()).not.toBeNull();
  act(() => document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true })));
  expect(popover()).toBeNull();
});

it("shows this window's lost daemon link on the daemon's row, and a peer's last error", () => {
  const since = new Date(Date.now() - 10 * 60_000).toISOString();
  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'incompatible',
        since,
        error: 'upgrade river-pilot on vm-1, then reconnect',
      },
    ],
  });
  renderBar({
    state: 'reconnecting',
    host: 'studio-mini',
    since,
    attempts: 9,
    error: 'ssh: timed out',
  });
  act(() => chip().click());
  const rows = [...popover()!.querySelectorAll<HTMLElement>('tbody tr')];
  expect(rows.map((row) => row.children[1].textContent)).toEqual(['unreachable', 'needs update']);
  expect(rows[0].children[1].getAttribute('title')).toContain('ssh: timed out');
  expect(rows[1].children[1].getAttribute('title')).toContain('upgrade river-pilot on vm-1');
});

it('shows live remote VM migration progress in StatusBar popover and ThreadNotice', () => {
  const since = new Date(Date.now() - 36_000).toISOString();
  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'reconnecting',
        since,
        error: 'migrating to River Pilot: Linking tool captures (47%)',
        migration: {
          version: 1,
          phase: 'migrating_captures',
          phaseLabel: 'Linking tool captures',
          detail: '146,450 / 311,614 files · 0 B extra disk',
          reason: 'Large history (16.4 GB database and 311k captures) — linking in place.',
          percent: 47,
          startedAt: Math.floor((Date.now() - 36_000) / 1000),
          updatedAt: Math.floor(Date.now() / 1000),
        },
      },
    ],
  });
  renderBar({ state: 'local' });
  act(() => chip().click());
  const rows = [...popover()!.querySelectorAll<HTMLElement>('tbody tr')];
  expect(rows[1].children[1].textContent).toBe('migrating 47%');
  expect(rows[1].children[1].getAttribute('title')).toContain('Linking tool captures');
  expect(rows[1].children[1].getAttribute('title')).toContain('16.4 GB database');

  act(() => {
    root.render(
      <ThreadNotice
        thread={threads[1]}
        save={vi.fn(async () => threads[1])}
        fail={vi.fn()}
      />,
    );
  });
  const notice = container.querySelector<HTMLElement>('.thread-notice[data-kind="migrating"]');
  expect(notice).not.toBeNull();
  expect(notice!.textContent).toContain('Migrating vm-1 to River Pilot — Linking tool captures');
  expect(notice!.textContent).toContain('47%');
  expect(notice!.textContent).toContain('146,450 / 311,614 files');
  expect(notice!.textContent).toContain("Why it’s taking a moment:");
  expect(notice!.textContent).toContain('16.4 GB database');
  const bar = notice!.querySelector('[role="progressbar"]');
  expect(bar?.getAttribute('aria-valuenow')).toBe('47');
});

it('shows clean needs-update notice on a thread whose host needs River Pilot installed', () => {
  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'incompatible',
        error: 'River Pilot is not installed on vm-1 yet — waiting for it to upgrade, or click Update to install it.',
      },
    ],
  });
  act(() => {
    root.render(
      <ThreadNotice
        thread={threads[1]}
        save={vi.fn(async () => threads[1])}
        fail={vi.fn()}
      />,
    );
  });
  const notice = container.querySelector<HTMLElement>('.thread-notice[data-kind="incompatible"]');
  expect(notice).not.toBeNull();
  expect(notice!.textContent).toContain('vm-1 needs a River Pilot update.');
  expect(notice!.textContent).toContain('not installed on vm-1 yet');
});

it('distinguishes refused hosts from needs-update hosts and guards invalid timestamps and startup prefetch', () => {
  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'incompatible',
        refused: true,
        error: 'duplicate host conflict',
      },
    ],
  });
  renderBar({ state: 'local' });
  act(() => chip().click());
  const rows = [...popover()!.querySelectorAll<HTMLElement>('tbody tr')];
  expect(rows[1].children[1].textContent).toBe('refused');

  // Refused hosts must NOT show the "needs a River Pilot update" banner above threads!
  act(() => {
    root.render(
      <ThreadNotice
        thread={threads[1]}
        save={vi.fn(async () => threads[1])}
        fail={vi.fn()}
      />,
    );
  });
  expect(container.querySelector('.thread-notice[data-kind="incompatible"]')).toBeNull();

  // A shared host reporting RIVER_PILOT_MISSING (`needsUpdate: true`) must NOT be
  // misclassified as refused, so Update River Pilot and needs-update notice stay available!
  const missingShared = {
    id: 'vm',
    name: 'vm-1',
    state: 'incompatible' as const,
    shared: true,
    needsUpdate: true,
    error: 'River Pilot is not installed on vm-1 yet — waiting for it to upgrade, or click Update to install it.',
  };
  expect(isHostRefusal(missingShared, true)).toBe(false);
  setHostsForTest({
    ...hostsSnapshot(),
    self: { ...hostsSnapshot().self, shared: true },
    hosts: [missingShared],
  });
  act(() => {
    root.render(
      <ThreadNotice
        thread={threads[1]}
        save={vi.fn(async () => threads[1])}
        fail={vi.fn()}
      />,
    );
  });
  const sharedMissingNotice = container.querySelector<HTMLElement>(
    '.thread-notice[data-kind="incompatible"]',
  );
  expect(sharedMissingNotice).not.toBeNull();
  expect(sharedMissingNotice!.textContent).toContain('vm-1 needs a River Pilot update.');

  // Restore non-shared self for subsequent assertions.
  setHostsForTest({
    ...hostsSnapshot(),
    self: { ...hostsSnapshot().self, shared: false },
  });

  // An explicit refusal still takes precedence over a stale needsUpdate flag.
  expect(
    isHostRefusal(
      {
        id: 'vm',
        name: 'vm-1',
        state: 'incompatible',
        refused: true,
        needsUpdate: true,
        error: 'shared daemon',
      },
      false,
    ),
  ).toBe(true);

  // OfflineHosts banner must NOT treat a migrating host (carried on wire
  // `state: 'reconnecting'` + `migration`) as an offline/failed host, while
  // still showing a genuinely offline `reconnecting` host without `migration`.
  const offlineSince = new Date(Date.now() - 36_000).toISOString();
  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'reconnecting',
        since: offlineSince,
        error: 'migrating to River Pilot: Linking tool captures (47%)',
        migration: {
          phase: 'migrating_captures',
          phaseLabel: 'Linking tool captures',
          percent: 47,
        },
      },
    ],
  });
  act(() => {
    root.render(<OfflineHosts threads={threads} />);
  });
  expect(container.querySelector('.offline-host')).toBeNull();

  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'reconnecting',
        since: offlineSince,
        error: 'connection reset',
      },
    ],
  });
  act(() => {
    root.render(<OfflineHosts threads={threads} />);
  });
  expect(container.querySelector('.offline-host')?.textContent).toContain('vm-1 offline since');

  // Invalid `since` on migrating host (carried on backwards-compatible `reconnecting`)
  // must never render "NaN d".
  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'reconnecting',
        since: 'not-a-date',
        error: 'migrating to River Pilot: Migrating database (100%)',
        migration: {
          phase: 'migrating_database',
          phaseLabel: 'Migrating database',
          percent: 150,
        },
      },
    ],
  });
  act(() => {
    root.render(
      <ThreadNotice
        thread={threads[1]}
        save={vi.fn(async () => threads[1])}
        fail={vi.fn()}
      />,
    );
  });
  const mig = container.querySelector<HTMLElement>('.thread-notice[data-kind="migrating"]');
  expect(mig).not.toBeNull();
  expect(mig!.textContent).not.toContain('NaN');
  expect(mig!.textContent).toContain('100%');

  expect(
    shouldStartupPrefetch({
      state: 'migrating',
      host: 'vm-1',
      since: new Date().toISOString(),
      attempts: 1,
      migration: { phase: 'verifying', phaseLabel: 'Verifying' },
    }),
  ).toBe(false);
  expect(
    shouldStartupPrefetch({
      state: 'incompatible',
      host: 'vm-1',
      error: 'not installed',
    }),
  ).toBe(false);
});
