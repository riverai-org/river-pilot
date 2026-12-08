// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import {
  type HostLink,
  type HostsState,
  hostsSnapshot,
  loadHosts,
  setHostsForTest,
} from '../src/hosts';
import { HostsSettings } from '../src/HostsSettings';

const eventHandlers = new Map<string, (event: { payload: unknown }) => void>();

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    eventHandlers.set(name, handler);
    return () => {
      eventHandlers.delete(name);
    };
  }),
}));
vi.mock('../src/api', () => ({ backend: vi.fn(), act: vi.fn() }));

const ENDPOINT_A = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
const ENDPOINT_B = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';
const ENDPOINT_C = 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc';
const SELF_ENDPOINT = '1111111111111111111111111111111111111111111111111111111111111111';

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.mocked(backend).mockResolvedValue({ hosts: [] });
  vi.mocked(invoke).mockReset().mockResolvedValue([]);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

const rowOf = (name: string) =>
  container.querySelector<HTMLTableRowElement>(
    `table.hosts-settings-table tr[data-host="${name}"]`,
  );

const buttonTexts = (row: Element | null) =>
  [...(row?.querySelectorAll('button') ?? [])].map((button) => button.textContent?.trim());

const findButton = (scope: ParentNode, label: string) =>
  [...scope.querySelectorAll<HTMLButtonElement>('button')].find(
    (button) => button.textContent?.trim() === label,
  );

it('loadHosts preserves irohHosts and self.irohEndpoint across live river-pilot-hosts updates', async () => {
  const initial: HostsState = {
    self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
    hosts: [
      {
        id: 'vm',
        name: 'vm-ada',
        state: 'connected',
        rttMs: 12,
        transport: 'iroh',
        irohPath: 'direct',
        irohAddr: '198.51.100.4:51820',
      },
    ],
    config: {
      defaultHost: '',
      hosts: [{ name: 'vm-ada', workspace: '/home/ada', command: [] }],
    },
    irohHosts: {
      endpoint: SELF_ENDPOINT,
      sshPort: 22,
      allow: [{ endpoint: ENDPOINT_A, name: 'laptop', addedAt: '2026-12-03T02:00:00Z' }],
      dial: [
        {
          host: 'vm-ada',
          endpoint: ENDPOINT_B,
          relays: ['https://use1-1.relay.example/'],
          addrs: [],
          fallbackSsh: true,
        },
      ],
    },
  };
  vi.mocked(backend).mockResolvedValueOnce(initial);
  const loaded = await loadHosts();
  expect(loaded.self.irohEndpoint).toBe(SELF_ENDPOINT);
  expect(loaded.irohHosts).toEqual(initial.irohHosts);
  expect(hostsSnapshot().irohHosts?.dial).toHaveLength(1);
  expect(listen).toHaveBeenCalledWith('river-pilot-hosts', expect.any(Function));
  expect(listen).toHaveBeenCalledWith('river-pilot-config', expect.any(Function));

  const handler = eventHandlers.get('river-pilot-hosts');
  expect(handler).toBeDefined();
  const updatedLink: HostLink = {
    id: 'vm',
    name: 'vm-ada',
    state: 'connected',
    rttMs: 49,
    transport: 'iroh',
    irohPath: 'relayed',
    irohRelay: 'https://use1-1.relay.example./',
  };
  handler!({ payload: { hosts: [updatedLink] } });
  expect(hostsSnapshot().hosts).toEqual([updatedLink]);
  expect(hostsSnapshot().irohHosts).toEqual(initial.irohHosts);

  // Bare `{ hosts: [] }` stub responses never clobber loaded state.
  vi.mocked(backend).mockResolvedValueOnce({ hosts: [] });
  await loadHosts();
  expect(hostsSnapshot().irohHosts).toEqual(initial.irohHosts);
  expect(hostsSnapshot().hosts).toEqual([updatedLink]);

  // Older daemon response omitting irohHosts clears any previous irohHosts state.
  vi.mocked(backend).mockResolvedValueOnce({
    self: { id: 'old-mac', name: 'old-mini' },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
  });
  const older = await loadHosts();
  expect(older.irohHosts).toBeUndefined();
  expect(hostsSnapshot().irohHosts).toBeUndefined();
});

it('handles river-pilot-hosts mid-loadHosts, out-of-order concurrent loadHosts, and setHostsForTest races', async () => {
  const hostEvent = eventHandlers.get('river-pilot-hosts');
  expect(hostEvent).toBeDefined();

  const gate = () => {
    let entered!: () => void;
    let resolve!: (value: unknown) => void;
    const ready = new Promise<void>((r) => {
      entered = r;
    });
    const mock = () =>
      new Promise((r) => {
        resolve = r;
        entered();
      });
    return { ready, resolve: (value: unknown) => resolve(value), mock };
  };

  // 1. Live `river-pilot-hosts` arriving mid-`loadHosts()` keeps fresher link status
  //    while applying `self`, `config`, and `irohHosts` from the response.
  const mid = gate();
  vi.mocked(backend).mockImplementationOnce(mid.mock);
  const midPromise = loadHosts();
  await mid.ready;
  const liveRelayed: HostLink = {
    id: 'vm',
    name: 'vm-ada',
    state: 'connected',
    rttMs: 51,
    transport: 'iroh',
    irohPath: 'relayed',
    irohRelay: 'https://use1-1.relay.example./',
  };
  hostEvent!({ payload: { hosts: [liveRelayed] } });
  mid.resolve({
    self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 9, transport: 'ssh' }],
    config: { defaultHost: '', hosts: [{ name: 'vm-ada', workspace: '', command: [] }] },
    irohHosts: {
      endpoint: SELF_ENDPOINT,
      sshPort: 22,
      allow: [{ endpoint: ENDPOINT_A, name: 'MacBook', addedAt: '2026-12-03T02:00:00Z' }],
      dial: [],
    },
  });
  const midResult = await midPromise;
  expect(midResult.hosts).toEqual([liveRelayed]);
  expect(midResult.irohHosts?.allow).toHaveLength(1);

  // 2. Out-of-order concurrent `loadHosts()` calls ignore the stale earlier response (`loadSeq`).
  const slow = gate();
  const fast = gate();
  vi.mocked(backend).mockImplementationOnce(slow.mock).mockImplementationOnce(fast.mock);
  const slowPromise = loadHosts();
  await slow.ready;
  const fastPromise = loadHosts();
  await fast.ready;
  fast.resolve({
    self: { id: 'mac', name: 'newer', irohEndpoint: SELF_ENDPOINT },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
    irohHosts: { endpoint: SELF_ENDPOINT, sshPort: 22, allow: [], dial: [] },
  });
  await fastPromise;
  expect(hostsSnapshot().self.name).toBe('newer');
  slow.resolve({
    self: { id: 'mac', name: 'stale', irohEndpoint: SELF_ENDPOINT },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
    irohHosts: {
      endpoint: SELF_ENDPOINT,
      sshPort: 22,
      allow: [{ endpoint: ENDPOINT_B, name: 'stale-peer' }],
      dial: [],
    },
  });
  await slowPromise;
  expect(hostsSnapshot().self.name).toBe('newer');
  expect(hostsSnapshot().irohHosts?.allow).toEqual([]);

  // 3. `setHostsForTest` bumps `loadSeq` so an in-flight `loadHosts()` cannot clobber it.
  const late = gate();
  vi.mocked(backend).mockImplementationOnce(late.mock);
  const latePromise = loadHosts();
  await late.ready;
  setHostsForTest({
    self: { id: 'test', name: 'pinned' },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
  });
  late.resolve({
    self: { id: 'mac', name: 'late-clobber' },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
  });
  await latePromise;
  expect(hostsSnapshot().self.name).toBe('pinned');
});

it('refreshes irohHosts on HostsSettings mount and on river-pilot-config updates', async () => {
  const initial: HostsState = {
    self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 18, transport: 'ssh' }],
    config: { defaultHost: '', hosts: [{ name: 'vm-ada', workspace: '', command: [] }] },
    irohHosts: { endpoint: SELF_ENDPOINT, sshPort: 22, allow: [], dial: [] },
  };
  const updated: HostsState = {
    ...initial,
    irohHosts: {
      endpoint: SELF_ENDPOINT,
      sshPort: 22,
      allow: [{ endpoint: ENDPOINT_A, name: 'Remote Laptop', addedAt: '2026-12-03T04:00:00Z' }],
      dial: [{ host: 'vm-ada', endpoint: ENDPOINT_B, relays: [], addrs: [], fallbackSsh: true }],
    },
  };
  let daemonState = initial;
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
  });
  vi.mocked(backend).mockImplementation(async (method: string) =>
    method === 'hosts' ? daemonState : { hosts: [] },
  );

  // Opening HostsSettings refreshes from the daemon on mount.
  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  expect(findButton(rowOf('vm-ada')!, 'Reach over Iroh')).toBeDefined();
  expect(container.querySelector('.hosts-allowed')).toBeNull();

  // An external `iroh-hosts.toml` change emits `river-pilot-config`, updating Allowed computers and row actions live.
  daemonState = updated;
  const configEvent = eventHandlers.get('river-pilot-config');
  expect(configEvent).toBeDefined();
  await act(async () => {
    configEvent!({ payload: {} });
  });
  expect(findButton(rowOf('vm-ada')!, 'Use direct SSH')).toBeDefined();
  const allowedItem = container.querySelector(`li[data-allowed-endpoint="${ENDPOINT_A}"]`);
  expect(allowedItem).not.toBeNull();
  expect(findButton(allowedItem!, 'Revoke')).toBeDefined();
});

it('renders Iroh direct, Iroh relayed, SSH fallback (with/without irohError and reconnecting), and plain SSH rows', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
    hosts: [
      {
        id: 'h1',
        name: 'vm-direct',
        state: 'connected',
        rttMs: 14,
        transport: 'iroh',
        irohPath: 'direct',
        irohAddr: '203.0.113.8:51820',
      },
      {
        id: 'h2',
        name: 'vm-relayed',
        state: 'connected',
        rttMs: 63,
        transport: 'iroh',
        irohPath: 'relayed',
        irohRelay: 'https://use1-1.relay.example./',
      },
      {
        id: 'h3',
        name: 'vm-fallback',
        state: 'connected',
        rttMs: 28,
        transport: 'ssh_fallback',
        irohError: 'relay handshake timed out',
      },
      {
        id: 'h3b',
        name: 'vm-fallback-no-err',
        state: 'connected',
        rttMs: 31,
        transport: 'ssh_fallback',
      },
      {
        id: 'h3c',
        name: 'vm-reconnecting-fb',
        state: 'reconnecting',
        transport: 'ssh_fallback',
        irohError: 'QUIC idle timeout',
      },
      {
        id: 'h4',
        name: 'vm-ssh',
        state: 'connected',
        rttMs: 19,
        transport: 'ssh',
      },
      {
        id: 'h5',
        name: 'vm-legacy',
        state: 'connected',
        rttMs: 21,
      },
      {
        id: 'h6',
        name: 'vm-iroh-no-rtt',
        state: 'connected',
        transport: 'iroh',
      },
    ],
    config: {
      defaultHost: '',
      hosts: [
        { name: 'vm-direct', workspace: '', command: [] },
        { name: 'vm-relayed', workspace: '', command: [] },
        { name: 'vm-fallback', workspace: '', command: [] },
        { name: 'vm-fallback-no-err', workspace: '', command: [] },
        { name: 'vm-reconnecting-fb', workspace: '', command: [] },
        { name: 'vm-ssh', workspace: '', command: [] },
        { name: 'vm-legacy', workspace: '', command: [] },
        { name: 'vm-iroh-no-rtt', workspace: '', command: [] },
      ],
    },
    irohHosts: {
      endpoint: SELF_ENDPOINT,
      sshPort: 22,
      allow: [],
      dial: [
        {
          host: 'vm-direct',
          endpoint: ENDPOINT_A,
          relays: [],
          addrs: [],
          fallbackSsh: true,
        },
        {
          host: 'vm-relayed',
          endpoint: ENDPOINT_B,
          relays: ['https://use1-1.relay.example./'],
          addrs: [],
          fallbackSsh: true,
        },
        {
          host: 'vm-fallback',
          endpoint: ENDPOINT_A,
          relays: [],
          addrs: [],
          fallbackSsh: true,
        },
      ],
    },
  });

  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));

  const statusCell = (name: string) =>
    rowOf(name)?.querySelector<HTMLTableCellElement>('td.hosts-cell-status');

  expect(statusCell('vm-direct')?.textContent).toBe('Iroh, direct · 14 ms');
  expect(statusCell('vm-direct')?.title).toBe('Direct to 203.0.113.8:51820');
  expect(rowOf('vm-direct')?.querySelector('.hosts-iroh-note')).toBeNull();

  expect(statusCell('vm-relayed')?.textContent).toBe('Iroh, relayed · 63 ms');
  expect(statusCell('vm-relayed')?.title).toBe('Relayed via use1-1.relay.example');

  expect(statusCell('vm-fallback')?.textContent).toBe('SSH fallback · 28 ms');
  expect(statusCell('vm-fallback')?.title).toContain('relay handshake timed out');
  const fallbackNote = rowOf('vm-fallback')?.querySelector<HTMLElement>('.hosts-iroh-note');
  expect(fallbackNote?.textContent).toBe('Iroh fallback: relay handshake timed out');
  expect(fallbackNote?.title).toBe('relay handshake timed out');
  expect(rowOf('vm-fallback')?.querySelector('[role="alert"]')).toBeNull();

  expect(statusCell('vm-fallback-no-err')?.textContent).toBe('SSH fallback · 31 ms');
  expect(statusCell('vm-fallback-no-err')?.title).toBe(
    'Fell back to direct SSH because Iroh could not connect',
  );
  expect(rowOf('vm-fallback-no-err')?.querySelector('.hosts-iroh-note')).toBeNull();

  expect(statusCell('vm-reconnecting-fb')?.textContent).toBe('offline');
  expect(statusCell('vm-reconnecting-fb')?.title).toBe(
    'Fell back to direct SSH: QUIC idle timeout',
  );
  expect(rowOf('vm-reconnecting-fb')?.querySelector('.hosts-iroh-note')?.textContent).toBe(
    'Iroh fallback: QUIC idle timeout',
  );

  expect(statusCell('vm-ssh')?.textContent).toBe('19 ms');
  expect(statusCell('vm-ssh')?.title).toBe('');

  expect(statusCell('vm-legacy')?.textContent).toBe('21 ms');
  expect(statusCell('vm-legacy')?.title).toBe('');

  expect(statusCell('vm-iroh-no-rtt')?.textContent).toBe('Iroh');

  // Reconnecting Iroh row shows link.error inline + in tooltip (never bare `offline`)
  // and keeps `Use direct SSH` visible.
  await act(async () => {
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
      hosts: [
        {
          id: 'h-err',
          name: 'vm-auth-err',
          state: 'reconnecting',
          transport: 'iroh',
          error: 'the connection closed before the daemon answered: Permission denied (publickey).',
        },
        {
          id: 'h-fb-err',
          name: 'vm-fb-err',
          state: 'reconnecting',
          transport: 'ssh_fallback',
          irohError:
            'Iroh path refused (SSH host-key verification failed): Host key verification failed.',
          error: 'ssh: connect to host vm-fb-err port 22: Connection refused',
        },
        {
          id: 'h-fb-no-iroh-err',
          name: 'vm-fb-no-iroh-err',
          state: 'reconnecting',
          transport: 'ssh_fallback',
          error: 'ssh: connect to host vm-fb-no-iroh-err port 22: Connection timed out',
        },
      ],
      config: {
        defaultHost: '',
        hosts: [
          { name: 'vm-auth-err', workspace: '', command: [] },
          { name: 'vm-fb-err', workspace: '', command: [] },
          { name: 'vm-fb-no-iroh-err', workspace: '', command: [] },
        ],
      },
      irohHosts: {
        endpoint: SELF_ENDPOINT,
        sshPort: 22,
        allow: [],
        dial: [
          {
            host: 'vm-auth-err',
            endpoint: ENDPOINT_A,
            relays: [],
            addrs: [],
            fallbackSsh: false,
          },
          {
            host: 'vm-fb-err',
            endpoint: ENDPOINT_B,
            relays: [],
            addrs: [],
            fallbackSsh: true,
          },
          {
            host: 'vm-fb-no-iroh-err',
            endpoint: ENDPOINT_B,
            relays: [],
            addrs: [],
            fallbackSsh: true,
          },
        ],
      },
    });
  });
  expect(statusCell('vm-auth-err')?.textContent).toBe('offline');
  expect(statusCell('vm-auth-err')?.title).toBe(
    'the connection closed before the daemon answered: Permission denied (publickey).',
  );
  expect(rowOf('vm-auth-err')?.querySelector('[role="alert"]')?.textContent).toBe(
    'the connection closed before the daemon answered: Permission denied (publickey).',
  );
  expect(findButton(rowOf('vm-auth-err')!, 'Use direct SSH')).toBeDefined();

  expect(statusCell('vm-fb-err')?.textContent).toBe('offline');
  expect(statusCell('vm-fb-err')?.title).toBe(
    'Fell back to direct SSH: Iroh path refused (SSH host-key verification failed): Host key verification failed.',
  );
  expect(rowOf('vm-fb-err')?.querySelector('.hosts-iroh-note')?.textContent).toContain(
    'Host key verification failed.',
  );
  expect(rowOf('vm-fb-err')?.querySelector('[role="alert"]')?.textContent).toBe(
    'ssh: connect to host vm-fb-err port 22: Connection refused',
  );
  expect(findButton(rowOf('vm-fb-err')!, 'Use direct SSH')).toBeDefined();

  // Reconnecting ssh_fallback without irohError still surfaces link.error in tooltip + alert.
  expect(statusCell('vm-fb-no-iroh-err')?.textContent).toBe('offline');
  expect(statusCell('vm-fb-no-iroh-err')?.title).toBe(
    'ssh: connect to host vm-fb-no-iroh-err port 22: Connection timed out',
  );
  expect(rowOf('vm-fb-no-iroh-err')?.querySelector('[role="alert"]')?.textContent).toBe(
    'ssh: connect to host vm-fb-no-iroh-err port 22: Connection timed out',
  );

  // Deduplicates when an action error (rowIrohError) matches link.error verbatim.
  const sameError =
    'the connection closed before the daemon answered: Permission denied (publickey).';
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'host_iroh_disable') throw new Error(sameError);
    return { hosts: [] };
  });
  await act(async () => {
    findButton(rowOf('vm-auth-err')!, 'Use direct SSH')!.click();
  });
  expect(rowOf('vm-auth-err')?.querySelectorAll('[role="alert"]')).toHaveLength(1);

  // Older daemon omitting irohHosts hides all Iroh buttons and allowed-computers UI.
  await act(async () => {
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini' },
      hosts: [{ id: 'h4', name: 'vm-ssh', state: 'connected', rttMs: 19 }],
      config: { defaultHost: '', hosts: [{ name: 'vm-ssh', workspace: '', command: [] }] },
    });
  });
  expect(buttonTexts(rowOf('vm-ssh'))).toEqual(['Make default', 'Reconnect', 'Remove']);
  expect(container.querySelector('.hosts-allowed')).toBeNull();
});

it('Reach over Iroh deduplicates same-batch double-clicks, shows progress, refreshes hosts, and reports errors cleanly', async () => {
  const before: HostsState = {
    self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 25, transport: 'ssh' }],
    config: { defaultHost: '', hosts: [{ name: 'vm-ada', workspace: '', command: [] }] },
    irohHosts: { endpoint: SELF_ENDPOINT, sshPort: 22, allow: [], dial: [] },
  };
  const after: HostsState = {
    ...before,
    hosts: [
      {
        id: 'vm',
        name: 'vm-ada',
        state: 'connected',
        rttMs: 18,
        transport: 'iroh',
        irohPath: 'direct',
        irohAddr: '198.51.100.9:51820',
      },
    ],
    irohHosts: {
      endpoint: SELF_ENDPOINT,
      sshPort: 22,
      allow: [],
      dial: [{ host: 'vm-ada', endpoint: ENDPOINT_A, relays: [], addrs: [], fallbackSsh: true }],
    },
  };
  let currentHosts = before;
  setHostsForTest(before);

  let finishReach!: (value: unknown) => void;
  vi.mocked(backend).mockImplementation((method: string) => {
    if (method === 'host_iroh_reach') {
      return new Promise((resolve) => {
        finishReach = (value) => {
          currentHosts = after;
          resolve(value);
        };
      });
    }
    if (method === 'hosts') return Promise.resolve(currentHosts);
    return Promise.resolve({ hosts: [] });
  });

  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));

  const reachButton = findButton(rowOf('vm-ada')!, 'Reach over Iroh');
  expect(reachButton).toBeDefined();

  // Two clicks in the same React batch dispatch only one `host_iroh_reach` call.
  await act(async () => {
    reachButton!.click();
    reachButton!.click();
  });
  const reachCalls = vi
    .mocked(backend)
    .mock.calls.filter(([method]) => method === 'host_iroh_reach');
  expect(reachCalls).toEqual([['host_iroh_reach', { host: 'vm-ada' }]]);
  const pendingButton = findButton(rowOf('vm-ada')!, 'Setting up Iroh…');
  expect(pendingButton).toBeDefined();
  expect(pendingButton?.disabled).toBe(true);

  await act(async () => {
    finishReach({ ok: true, host: 'vm-ada' });
  });

  expect(backend).toHaveBeenCalledWith('hosts', {});
  expect(findButton(rowOf('vm-ada')!, 'Use direct SSH')).toBeDefined();
  expect(rowOf('vm-ada')?.querySelector('td.hosts-cell-status')?.textContent).toBe(
    'Iroh, direct · 18 ms',
  );
  expect(fail).not.toHaveBeenCalled();

  // Error path: failed reach reports via fail and renders an inline alert without `Error: ` prefix.
  const boom = new Error('Iroh probe to vm-ada failed before switchover');
  currentHosts = before;
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'host_iroh_reach') throw boom;
    if (method === 'hosts') return currentHosts;
    return { hosts: [] };
  });
  await act(async () => {
    setHostsForTest(before);
  });
  await act(async () => {
    findButton(rowOf('vm-ada')!, 'Reach over Iroh')!.click();
  });
  expect(fail).toHaveBeenCalledWith(boom);
  expect(rowOf('vm-ada')?.querySelector('[role="alert"]')?.textContent).toBe(
    'Iroh probe to vm-ada failed before switchover',
  );
  const retryButton = findButton(rowOf('vm-ada')!, 'Reach over Iroh');
  expect(retryButton).toBeDefined();
  expect(retryButton?.disabled).toBe(false);

  // Retrying clears the inline error and completes cleanly.
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'host_iroh_reach') {
      currentHosts = after;
      return { ok: true, host: 'vm-ada' };
    }
    if (method === 'hosts') return currentHosts;
    return { hosts: [] };
  });
  await act(async () => {
    retryButton!.click();
  });
  expect(rowOf('vm-ada')?.querySelector('[role="alert"]')).toBeNull();
  expect(findButton(rowOf('vm-ada')!, 'Use direct SSH')).toBeDefined();
});

it('Use direct SSH deduplicates double-clicks, calls host_iroh_disable, refreshes hosts, and reports errors', async () => {
  const before: HostsState = {
    self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
    hosts: [
      {
        id: 'vm',
        name: 'vm-ada',
        state: 'connected',
        rttMs: 15,
        transport: 'iroh',
        irohPath: 'direct',
      },
    ],
    config: { defaultHost: '', hosts: [{ name: 'vm-ada', workspace: '', command: [] }] },
    irohHosts: {
      endpoint: SELF_ENDPOINT,
      sshPort: 22,
      allow: [],
      dial: [{ host: 'vm-ada', endpoint: ENDPOINT_A, relays: [], addrs: [], fallbackSsh: true }],
    },
  };
  const after: HostsState = {
    ...before,
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 17, transport: 'ssh' }],
    irohHosts: { endpoint: SELF_ENDPOINT, sshPort: 22, allow: [], dial: [] },
  };
  let currentHosts = before;
  setHostsForTest(before);

  let finishDisable!: (value: unknown) => void;
  vi.mocked(backend).mockImplementation((method: string) => {
    if (method === 'host_iroh_disable') {
      return new Promise((resolve) => {
        finishDisable = (value) => {
          currentHosts = after;
          resolve(value);
        };
      });
    }
    if (method === 'hosts') return Promise.resolve(currentHosts);
    return Promise.resolve({ hosts: [] });
  });

  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  const disableButton = findButton(rowOf('vm-ada')!, 'Use direct SSH');
  expect(disableButton).toBeDefined();
  expect(findButton(rowOf('vm-ada')!, 'Reach over Iroh')).toBeUndefined();

  await act(async () => {
    disableButton!.click();
    disableButton!.click();
  });
  const disableCalls = vi
    .mocked(backend)
    .mock.calls.filter(([method]) => method === 'host_iroh_disable');
  expect(disableCalls).toEqual([['host_iroh_disable', { host: 'vm-ada' }]]);
  expect(findButton(rowOf('vm-ada')!, 'Switching…')?.disabled).toBe(true);

  await act(async () => {
    finishDisable({ removed: true, redialed: true });
  });
  expect(backend).toHaveBeenCalledWith('hosts', {});
  expect(findButton(rowOf('vm-ada')!, 'Reach over Iroh')).toBeDefined();
  expect(rowOf('vm-ada')?.querySelector('td.hosts-cell-status')?.textContent).toBe('17 ms');
  expect(fail).not.toHaveBeenCalled();

  // Error path on `host_iroh_disable`: calls `fail`, renders inline alert, and re-enables button.
  currentHosts = before;
  const disableErr = new Error('iroh-hosts.toml is locked');
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'host_iroh_disable') throw disableErr;
    if (method === 'hosts') return currentHosts;
    return { hosts: [] };
  });
  await act(async () => {
    setHostsForTest(before);
  });
  await act(async () => {
    findButton(rowOf('vm-ada')!, 'Use direct SSH')!.click();
  });
  expect(fail).toHaveBeenCalledWith(disableErr);
  expect(rowOf('vm-ada')?.querySelector('[role="alert"]')?.textContent).toBe(disableErr.message);
  expect(findButton(rowOf('vm-ada')!, 'Use direct SSH')?.disabled).toBe(false);
});

it('hides Allowed computers when empty, sanitizes names in <bdi>, styles danger confirm, and revokes safely', async () => {
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  try {
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
      hosts: [],
      config: { defaultHost: '', hosts: [] },
      irohHosts: { endpoint: SELF_ENDPOINT, sshPort: 22, allow: [], dial: [] },
    });
    await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
    expect(container.querySelector('.hosts-allowed')).toBeNull();

    const populated: HostsState = {
      self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
      hosts: [],
      config: { defaultHost: '', hosts: [] },
      irohHosts: {
        endpoint: SELF_ENDPOINT,
        sshPort: 22,
        allow: [
          {
            endpoint: ENDPOINT_A,
            name: 'Work\u202e\x07Laptop',
            addedAt: '2026-12-03T02:00:00Z',
          },
          {
            endpoint: ENDPOINT_B,
            name: 'Home-Mini',
            addedAt: '2026-12-01T10:30:00Z',
          },
          {
            endpoint: ENDPOINT_C,
            name: '\u202e\x07\u200b',
          },
        ],
        linked: [ENDPOINT_B],
        dial: [],
      },
    };
    const afterRevoke: HostsState = {
      ...populated,
      irohHosts: {
        endpoint: SELF_ENDPOINT,
        sshPort: 22,
        allow: populated.irohHosts!.allow.slice(1),
        dial: [],
      },
    };
    let currentHosts = populated;
    let finishDisallow!: (value: unknown) => void;
    vi.mocked(backend).mockImplementation((method: string) => {
      if (method === 'host_iroh_disallow') {
        return new Promise((resolve) => {
          finishDisallow = (value) => {
            currentHosts = afterRevoke;
            resolve(value);
          };
        });
      }
      if (method === 'hosts') return Promise.resolve(currentHosts);
      return Promise.resolve({ hosts: [] });
    });
    await act(async () => {
      setHostsForTest(populated);
    });

    const section = container.querySelector<HTMLElement>('.hosts-allowed');
    expect(section).not.toBeNull();
    expect(section?.querySelector('h4')?.textContent).toBe('Allowed computers');

    const firstItem = section!.querySelector<HTMLLIElement>(
      `li[data-allowed-endpoint="${ENDPOINT_A}"]`,
    )!;
    const bdi = firstItem.querySelector('strong bdi');
    expect(bdi).not.toBeNull();
    expect(bdi?.textContent).toBe('Work Laptop');
    const code = firstItem.querySelector<HTMLElement>('code.hosts-allowed-id')!;
    expect(code.textContent).toBe(`${ENDPOINT_A.slice(0, 10)}…`);
    expect(code.title).toBe(ENDPOINT_A);
    // Only a computer granted native links is marked as one.
    expect(firstItem.querySelector('[data-native-link]')).toBeNull();
    expect(
      section!.querySelector(`li[data-allowed-endpoint="${ENDPOINT_B}"] [data-native-link]`),
    ).not.toBeNull();
    expect(firstItem.textContent).toContain('Added ');

    // A name that becomes empty after stripping control/bidi chars falls back to the short endpoint ID.
    const emptyNameItem = section!.querySelector<HTMLLIElement>(
      `li[data-allowed-endpoint="${ENDPOINT_C}"]`,
    )!;
    expect(emptyNameItem.querySelector('strong bdi')?.textContent).toBe(
      `${ENDPOINT_C.slice(0, 10)}…`,
    );
    expect(findButton(emptyNameItem, 'Revoke')?.getAttribute('aria-label')).toBe(
      `Revoke ${ENDPOINT_C.slice(0, 10)}…`,
    );

    // First click opens inline confirm without invoking host_iroh_disallow yet.
    await act(async () => {
      findButton(firstItem, 'Revoke')!.click();
    });
    expect(backend).not.toHaveBeenCalledWith('host_iroh_disallow', expect.anything());
    const confirmButton = findButton(firstItem, 'Confirm revoke')!;
    expect(confirmButton).toBeDefined();
    expect(confirmButton.classList.contains('danger')).toBe(true);
    expect(style.textContent).toContain('.hosts-allowed-actions .danger');
    expect(findButton(firstItem, 'Cancel')).toBeDefined();

    // Cancel dismisses inline confirm cleanly.
    await act(async () => {
      findButton(firstItem, 'Cancel')!.click();
    });
    expect(findButton(firstItem, 'Revoke')).toBeDefined();
    expect(findButton(firstItem, 'Confirm revoke')).toBeUndefined();

    // Confirm revoke deduplicates same-batch double-clicks, shows `Revoking…`, and sends full endpoint.
    await act(async () => {
      findButton(firstItem, 'Revoke')!.click();
    });
    await act(async () => {
      const btn = findButton(firstItem, 'Confirm revoke')!;
      btn.click();
      btn.click();
    });
    const disallowCalls = vi
      .mocked(backend)
      .mock.calls.filter(([method]) => method === 'host_iroh_disallow');
    expect(disallowCalls).toEqual([['host_iroh_disallow', { endpoint: ENDPOINT_A }]]);
    const revokingButton = findButton(firstItem, 'Revoking…');
    expect(revokingButton).toBeDefined();
    expect(revokingButton?.disabled).toBe(true);

    await act(async () => {
      finishDisallow({ removed: true });
    });
    expect(backend).toHaveBeenCalledWith('hosts', {});
    expect(container.querySelector(`li[data-allowed-endpoint="${ENDPOINT_A}"]`)).toBeNull();
    expect(container.querySelector(`li[data-allowed-endpoint="${ENDPOINT_B}"]`)).not.toBeNull();
    expect(fail).not.toHaveBeenCalled();

    // Revoke error reports via fail and renders inline alert.
    const revokeErr = new Error('iroh-hosts.toml is read-only');
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method === 'host_iroh_disallow') throw revokeErr;
      if (method === 'hosts') return currentHosts;
      return { hosts: [] };
    });
    const secondItem = container.querySelector<HTMLLIElement>(
      `li[data-allowed-endpoint="${ENDPOINT_B}"]`,
    )!;
    await act(async () => {
      findButton(secondItem, 'Revoke')!.click();
    });
    await act(async () => {
      findButton(secondItem, 'Confirm revoke')!.click();
    });
    expect(fail).toHaveBeenCalledWith(revokeErr);
    expect(secondItem.querySelector('[role="alert"]')?.textContent).toBe(revokeErr.message);
  } finally {
    style.remove();
  }
});

it('hides Reach over Iroh on shared/command/inbound/outdated hosts while keeping Use direct SSH when a dial route exists', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
    hosts: [
      { id: 'p1', name: 'vm-personal', state: 'connected', rttMs: 20, transport: 'ssh' },
      { id: 's1', name: 'team@shared-link', state: 'connected', rttMs: 25, shared: true },
      {
        id: 's2',
        name: 'team@daemon-shared',
        state: 'connected',
        rttMs: 25,
        daemon: { shared: true },
      },
      {
        name: 'team@shared-refused',
        state: 'incompatible',
        error: 'team-box is a shared daemon and does not accept trusted host links',
      },
      {
        name: 'vm-outdated',
        state: 'incompatible',
        error: 'protocol version mismatch on the remote host',
      },
      { id: 's3', name: 'team@shared-with-dial', state: 'connected', rttMs: 25, shared: true },
      {
        name: 'team@refused-with-dial',
        state: 'incompatible',
        error: 'team-box is a shared daemon and does not accept trusted host links',
      },
      {
        name: 'vm-outdated-with-dial',
        state: 'incompatible',
        error: 'protocol version mismatch on the remote host',
      },
      { id: 'c1', name: 'custom-cmd', state: 'connected', rttMs: 5 },
      { id: 'in1', name: 'inbound-peer', state: 'connected', inbound: true },
    ],
    config: {
      defaultHost: '',
      hosts: [
        { name: 'vm-personal', workspace: '', command: [] },
        { name: 'team@shared-link', workspace: '', command: [] },
        { name: 'team@daemon-shared', workspace: '', command: [] },
        { name: 'team@shared-refused', workspace: '', command: [] },
        { name: 'vm-outdated', workspace: '', command: [] },
        { name: 'team@shared-with-dial', workspace: '', command: [] },
        { name: 'team@refused-with-dial', workspace: '', command: [] },
        { name: 'vm-outdated-with-dial', workspace: '', command: [] },
        { name: 'custom-cmd', workspace: '', command: ['/bin/sh', '-c', 'true'] },
      ],
    },
    irohHosts: {
      endpoint: SELF_ENDPOINT,
      sshPort: 22,
      allow: [],
      dial: [
        {
          host: 'team@shared-with-dial',
          endpoint: ENDPOINT_A,
          relays: [],
          addrs: [],
          fallbackSsh: true,
        },
        {
          host: 'team@refused-with-dial',
          endpoint: ENDPOINT_B,
          relays: [],
          addrs: [],
          fallbackSsh: true,
        },
        {
          host: 'vm-outdated-with-dial',
          endpoint: ENDPOINT_C,
          relays: [],
          addrs: [],
          fallbackSsh: true,
        },
      ],
    },
  });

  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));

  expect(buttonTexts(rowOf('vm-personal'))).toContain('Reach over Iroh');
  for (const hidden of [
    'team@shared-link',
    'team@daemon-shared',
    'team@shared-refused',
    'vm-outdated',
    'custom-cmd',
    'inbound-peer',
  ]) {
    expect(buttonTexts(rowOf(hidden)), hidden).not.toContain('Reach over Iroh');
    expect(buttonTexts(rowOf(hidden)), hidden).not.toContain('Use direct SSH');
  }

  // Hosts with an existing Iroh dial route retain the "Use direct SSH" escape hatch even if
  // they later become outdated, remote-shared, or shared-refused.
  for (const escapeHatch of [
    'team@shared-with-dial',
    'team@refused-with-dial',
    'vm-outdated-with-dial',
  ]) {
    expect(buttonTexts(rowOf(escapeHatch)), escapeHatch).toContain('Use direct SSH');
    expect(buttonTexts(rowOf(escapeHatch)), escapeHatch).not.toContain('Reach over Iroh');
  }

  // On a shared daemon itself, neither button is offered even on a non-shared row.
  await act(async () => {
    setHostsForTest({
      self: { id: 'team-box', name: 'team-box', shared: true, irohEndpoint: SELF_ENDPOINT },
      hosts: [{ id: 'p1', name: 'vm-personal', state: 'connected', rttMs: 20 }],
      config: {
        defaultHost: '',
        hosts: [{ name: 'vm-personal', workspace: '', command: [] }],
      },
      irohHosts: { endpoint: SELF_ENDPOINT, sshPort: 22, allow: [], dial: [] },
    });
    root.render(<HostsSettings fail={fail} setAccess={vi.fn()} sharedDaemon />);
  });
  expect(buttonTexts(rowOf('vm-personal'))).not.toContain('Reach over Iroh');
  expect(buttonTexts(rowOf('vm-personal'))).not.toContain('Use direct SSH');
});

it('handles Object.prototype property names (__proto__, constructor, toString) without crashing or leaking errors', async () => {
  const state: HostsState = {
    self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
    hosts: [
      { id: 'h-proto', name: '__proto__', state: 'connected', rttMs: 11, transport: 'ssh' },
      { id: 'h-ctor', name: 'constructor', state: 'connected', rttMs: 12, transport: 'ssh' },
      { id: 'h-tostr', name: 'toString', state: 'connected', rttMs: 13, transport: 'ssh' },
    ],
    config: {
      defaultHost: '',
      hosts: [
        { name: '__proto__', workspace: '', command: [] },
        { name: 'constructor', workspace: '', command: [] },
        { name: 'toString', workspace: '', command: [] },
      ],
    },
    irohHosts: { endpoint: SELF_ENDPOINT, sshPort: 22, allow: [], dial: [] },
  };
  setHostsForTest(state);
  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));

  // None of the prototype-keyed aliases render inherited Object.prototype values as alerts.
  for (const alias of ['__proto__', 'constructor', 'toString']) {
    expect(rowOf(alias)?.querySelector('[role="alert"]')).toBeNull();
    expect(findButton(rowOf(alias)!, 'Reach over Iroh')).toBeDefined();
  }

  // Setting and clearing an inline error on `__proto__` and `toString` works cleanly in the Map.
  const protoErr = new Error('probe timed out for __proto__');
  const toStrErr = new Error('probe timed out for toString');
  vi.mocked(backend).mockImplementation(async (method: string, params?: unknown) => {
    const host = (params as { host?: string } | undefined)?.host;
    if (method === 'host_iroh_reach' && host === '__proto__') throw protoErr;
    if (method === 'host_iroh_reach' && host === 'toString') throw toStrErr;
    return { hosts: [] };
  });
  await act(async () => {
    findButton(rowOf('__proto__')!, 'Reach over Iroh')!.click();
  });
  await act(async () => {
    findButton(rowOf('toString')!, 'Reach over Iroh')!.click();
  });
  expect(rowOf('__proto__')?.querySelector('[role="alert"]')?.textContent).toBe(protoErr.message);
  expect(rowOf('toString')?.querySelector('[role="alert"]')?.textContent).toBe(toStrErr.message);
  expect(rowOf('constructor')?.querySelector('[role="alert"]')).toBeNull();

  // Retrying `__proto__` succeeds and clears only `__proto__`'s error.
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'host_iroh_reach') return { ok: true, host: '__proto__' };
    if (method === 'hosts') return state;
    return { hosts: [] };
  });
  await act(async () => {
    findButton(rowOf('__proto__')!, 'Reach over Iroh')!.click();
  });
  expect(rowOf('__proto__')?.querySelector('[role="alert"]')).toBeNull();
  expect(rowOf('toString')?.querySelector('[role="alert"]')?.textContent).toBe(toStrErr.message);
});

it('scopes rowIrohError to the dialed row when a dialed host and an inbound peer share a name', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
    hosts: [
      { id: 'dialed-id', name: 'dev', state: 'connected', rttMs: 15, transport: 'ssh' },
      { id: 'inbound-id', name: 'dev', state: 'connected', inbound: true },
    ],
    config: {
      defaultHost: '',
      hosts: [{ name: 'dev', workspace: '', command: [] }],
    },
    irohHosts: { endpoint: SELF_ENDPOINT, sshPort: 22, allow: [], dial: [] },
  });
  const reachErr = new Error('SSH bootstrap failed on dialed dev');
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'host_iroh_reach') throw reachErr;
    return { hosts: [] };
  });

  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));

  const devRows = [
    ...container.querySelectorAll<HTMLTableRowElement>(
      'table.hosts-settings-table tr[data-host="dev"]',
    ),
  ];
  expect(devRows).toHaveLength(2);
  const [dialedRow, inboundRow] = devRows;
  expect(dialedRow.querySelector('strong')?.textContent).toBe('dev (dialed-i)');
  expect(inboundRow.querySelector('strong')?.textContent).toBe('dev (inbound-)');

  await act(async () => {
    findButton(dialedRow, 'Reach over Iroh')!.click();
  });
  expect(fail).toHaveBeenCalledWith(reachErr);
  expect(dialedRow.querySelector('[role="alert"]')?.textContent).toBe(reachErr.message);
  expect(inboundRow.querySelector('[role="alert"]')).toBeNull();
});

it('isolates post-action loadHosts refresh failures from reach, disable, and revoke inline errors', async () => {
  const refreshErr = new Error('temporary hosts refresh hiccup');
  const initial: HostsState = {
    self: { id: 'mac', name: 'studio-mini', irohEndpoint: SELF_ENDPOINT },
    hosts: [
      { id: 'h1', name: 'vm-reach', state: 'connected', rttMs: 12, transport: 'ssh' },
      {
        id: 'h2',
        name: 'vm-disable',
        state: 'connected',
        rttMs: 14,
        transport: 'iroh',
        irohPath: 'direct',
      },
    ],
    config: {
      defaultHost: '',
      hosts: [
        { name: 'vm-reach', workspace: '', command: [] },
        { name: 'vm-disable', workspace: '', command: [] },
      ],
    },
    irohHosts: {
      endpoint: SELF_ENDPOINT,
      sshPort: 22,
      allow: [{ endpoint: ENDPOINT_A, name: 'Laptop', addedAt: '2026-12-03T02:00:00Z' }],
      dial: [
        { host: 'vm-disable', endpoint: ENDPOINT_B, relays: [], addrs: [], fallbackSsh: true },
      ],
    },
  };
  setHostsForTest(initial);
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'host_iroh_reach') return { ok: true, host: 'vm-reach' };
    if (method === 'host_iroh_disable') return { removed: true, redialed: true };
    if (method === 'host_iroh_disallow') return { removed: true };
    if (method === 'hosts') throw refreshErr;
    return { hosts: [] };
  });

  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  fail.mockClear();

  await act(async () => {
    findButton(rowOf('vm-reach')!, 'Reach over Iroh')!.click();
  });
  expect(fail).toHaveBeenCalledWith(refreshErr);
  expect(rowOf('vm-reach')?.querySelector('[role="alert"]')).toBeNull();

  fail.mockClear();
  await act(async () => {
    findButton(rowOf('vm-disable')!, 'Use direct SSH')!.click();
  });
  expect(fail).toHaveBeenCalledWith(refreshErr);
  expect(rowOf('vm-disable')?.querySelector('[role="alert"]')).toBeNull();

  fail.mockClear();
  const allowedItem = container.querySelector<HTMLLIElement>(
    `li[data-allowed-endpoint="${ENDPOINT_A}"]`,
  )!;
  await act(async () => {
    findButton(allowedItem, 'Revoke')!.click();
  });
  await act(async () => {
    findButton(allowedItem, 'Confirm revoke')!.click();
  });
  expect(fail).toHaveBeenCalledWith(refreshErr);
  expect(allowedItem.querySelector('[role="alert"]')).toBeNull();
  // Confirm state still closes because `host_iroh_disallow` itself succeeded.
  expect(findButton(allowedItem, 'Confirm revoke')).toBeUndefined();
});
