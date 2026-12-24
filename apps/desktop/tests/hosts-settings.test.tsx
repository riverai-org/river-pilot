// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { invoke } from '@tauri-apps/api/core';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { hostsSnapshot, setHostsForTest } from '../src/hosts';
import { HostsSettings } from '../src/HostsSettings';
import { DaemonCapabilities } from '../src/hooks';
import { refreshSharing } from '../src/sharingOffers';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({ backend: vi.fn(), act: vi.fn() }));

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const props = { fail, setAccess: vi.fn() };

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.mocked(backend).mockResolvedValue({ hosts: [] });
  vi.mocked(invoke).mockReset().mockResolvedValue([]);
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [
      { id: 'vm', name: 'vm-dana', state: 'connected', rttMs: 41 },
      { id: 'box', name: 'devbox', state: 'connected', inbound: true },
      { name: 'vm-new', state: 'connecting' },
    ],
    config: {
      defaultHost: '',
      hosts: [
        { name: 'vm-dana', workspace: '/home/dana', command: [] },
        { name: 'vm-new', workspace: '', command: [] },
      ],
    },
  });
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

const selects = () =>
  [...container.querySelectorAll<HTMLSelectElement>('table select')].map((select) => [
    select.getAttribute('aria-label'),
    select.value,
  ]);

it('checks GitHub separately for local and supported personal computers, not older or shared peers', async () => {
  const capabilities = ['github_cli_status'];
  const linked = { state: 'connected' as const, inbound: true, daemon: { capabilities } };
  setHostsForTest({
    self: { id: 'mac', name: 'studio' },
    hosts: [
      { ...linked, id: 'vm', name: 'VM' },
      { ...linked, id: 'shared', name: 'shared', shared: true },
      { ...linked, id: 'old', name: 'old', daemon: { capabilities: [] } },
    ],
  });
  let finish!: (result: unknown) => void;
  const pending = new Promise((resolve) => {
    finish = resolve;
  });
  const checks: unknown[] = [];
  vi.mocked(backend).mockImplementation(async (method, params) => {
    if (method !== 'github_cli_status') return { hosts: [] };
    checks.push(params);
    if ('host' in params) return { state: 'signedOut' };
    if (checks.length === 1) return { state: 'notFound' };
    return pending;
  });
  await act(async () =>
    root.render(
      <DaemonCapabilities.Provider value={capabilities}>
        <HostsSettings fail={fail} setAccess={vi.fn()} />
      </DaemonCapabilities.Provider>,
    ),
  );
  expect(checks).toEqual([{}, { host: 'vm' }]);
  const [local, remote] = container.querySelectorAll('.github-status');
  expect(local.textContent).toContain('PATH');
  expect(remote.textContent).toContain('gh auth login');
  const button = local.querySelector('button')!;
  await act(async () => button.click());
  expect(checks.at(-1)).toEqual({});
  expect(button.disabled).toBe(true);
  expect(local.textContent).not.toContain('PATH');
  await act(async () =>
    finish({
      state: 'connected',
      login: 'octo-cat',
      version: '2.88.1',
      path: '/opt/homebrew/bin/gh',
      checkedAt: '2026-12-20T08:30:00Z',
      lastSyncAt: '2026-12-19T08:30:00Z',
    }),
  );
  expect(local.textContent).toContain('Connected as octo-cat');
  expect(local.textContent).toContain('/opt/homebrew/bin/gh');
  expect(local.textContent).not.toContain('Not recorded');
  expect(button.disabled).toBe(false);
  expect(remote.textContent).toContain('Not signed in');
});

it('sets whether each linked host may run commands here, by its id', async () => {
  const setAccess = vi.fn();
  await act(async () =>
    root.render(
      <HostsSettings fail={fail} access={{ hosts: { box: 'allow' } }} setAccess={setAccess} />,
    ),
  );
  // A host that dialed in is listed too, without the dialing buttons; one
  // not linked yet has no id to set. Unlisted hosts default to off.
  expect(selects()).toEqual([
    ['Commands from vm-dana', 'off'],
    ['Commands from devbox', 'allow'],
  ]);
  const rowOf = (name: string) =>
    [...container.querySelectorAll('tr')].find((row) => row.textContent?.includes(name))!;
  expect(rowOf('devbox').querySelectorAll('button')).toHaveLength(0);
  expect(rowOf('vm-dana').querySelectorAll('button')).toHaveLength(3);
  const vm = container.querySelector<HTMLSelectElement>('table select')!;
  await act(async () => {
    vm.value = 'allow';
    vm.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(setAccess).toHaveBeenCalledWith('vm', 'allow');
});

it('offers no commands setting for a daemon from before it', async () => {
  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  expect(selects()).toEqual([]);
});

it('keeps a separate switch for each of two hosts that share a name', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [
      { id: 'dialed-id', name: 'dev', state: 'connected' },
      { id: 'inbound-id', name: 'dev', state: 'connected', inbound: true },
      // The dialed host, which also dialed in: listed once.
      { id: 'dialed-id', name: 'dev', state: 'connected', inbound: true },
    ],
    config: { defaultHost: '', hosts: [{ name: 'dev', workspace: '', command: [] }] },
  });
  const setAccess = vi.fn();
  await act(async () =>
    root.render(
      <HostsSettings
        fail={fail}
        access={{ hosts: { 'inbound-id': 'allow' } }}
        setAccess={setAccess}
      />,
    ),
  );
  expect(selects()).toEqual([
    ['Commands from dev (dialed-i)', 'off'],
    ['Commands from dev (inbound-)', 'allow'],
  ]);
  const [dialedSwitch] = container.querySelectorAll<HTMLSelectElement>('table select');
  await act(async () => {
    dialedSwitch.value = 'allow';
    dialedSwitch.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(setAccess).toHaveBeenCalledWith('dialed-id', 'allow');
});

it('shows each linked host’s sign-ins both ways, and signs it out or in', async () => {
  const signIns = {
    hosts: {
      vm: {
        'stand-in': {
          label: 'Stand-in',
          given: { kind: 'signed_in', at: '2026-11-25T00:00:00Z' },
        },
      },
      box: {
        'stand-in': {
          label: 'Stand-in',
          given: {
            kind: 'failed',
            detail: 'Stand-in refused to sign in another computer',
            at: '2026-11-25T00:00:00Z',
          },
          received: { kind: 'signed_in', at: '2026-11-25T00:00:00Z' },
        },
      },
    },
  };
  vi.mocked(backend).mockImplementation(async (method: string) =>
    method === 'linked_sign_ins' ? signIns : { hosts: [] },
  );
  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  const lines = () =>
    [...container.querySelectorAll('tr.linked-sign-in [role="status"]')].map(
      (line) => line.textContent,
    );
  expect(lines()).toEqual([
    'Signed vm-dana in to Stand-inSign out',
    'Couldn’t sign devbox in to Stand-in: Stand-in refused to sign in another computerTry again',
    'devbox signed this computer in to Stand-in',
  ]);
  const signOut = container.querySelector<HTMLButtonElement>(
    'button[aria-label="Sign vm-dana out of Stand-in"]',
  )!;
  await act(async () => signOut.click());
  expect(backend).toHaveBeenCalledWith('linked_sign_in_release', {
    host: 'vm',
    account: 'stand-in',
  });
  const retry = container.querySelector<HTMLButtonElement>(
    'button[aria-label="Sign devbox in to Stand-in"]',
  )!;
  await act(async () => retry.click());
  expect(backend).toHaveBeenCalledWith('linked_sign_in_offer', {
    host: 'box',
    account: 'stand-in',
  });
  expect(fail).not.toHaveBeenCalled();
});

it('says which model a server kept, how to change it, and what sharing that means', async () => {
  const kept = {
    model: 'own-model (Own)',
    command: 'river-pilot-daemon sign-in default stand-in',
    shares: true,
  };
  const stays = 'vm-dana keeps using own-model (Own) for new threads.';
  const change = `${stays} To use Stand-in’s model instead, run ${kept.command} on vm-dana.`;
  const sends = (is: string) => `What new threads send to that model ${is} shared with Stand-in.`;
  const offer = { account: 'stand-in', name: 'Stand-in', signIn: 1, revision: 1, offered: true };
  const on = { ...offer, enabled: true, required: true };
  const off = { ...offer, enabled: false, required: true };
  for (const [said, offers, expected] of [
    // Nothing read of what it shares.
    [kept, [], `${change} ${sends('may be')}`],
    [kept, [on], `${change} ${sends('is')}`],
    // The account's model needs sharing, which is off.
    [kept, [off], stays],
    [kept, [{ ...off, required: false }], change],
    // Off, and not offered to this account.
    [kept, [{ ...off, required: false, offered: false }], change],
    // Another account's sharing says nothing of this one's.
    [kept, [{ ...on, account: 'other' }], `${change} ${sends('may be')}`],
    // A service that asks to share nothing.
    [{ ...kept, shares: false }, [], change],
    // A server from before it said so, or one that kept nothing.
    [undefined, [on], undefined],
  ] as const) {
    const given = { kind: 'signed_in', at: '2026-11-25T00:00:00Z', kept: said };
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method === 'linked_sign_ins')
        return { hosts: { vm: { 'stand-in': { label: 'Stand-in', given } } } };
      if (method === 'provider_sharing') return { accounts: ['stand-in', 'other'], offers };
      return { hosts: [] };
    });
    await act(async () => refreshSharing());
    await act(async () => root.render(<HostsSettings key={Math.random()} {...props} />));
    const lines = [...container.querySelectorAll('tr.linked-sign-in [role="status"]')];
    expect(lines.map((line) => line.textContent)).toEqual([
      'Signed vm-dana in to Stand-inSign out',
      ...(expected ? [expected] : []),
    ]);
  }
  expect(fail).not.toHaveBeenCalled();
});

it('uses one unified Hosts form with no separate shared-daemon section', async () => {
  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  expect(container.querySelectorAll('form')).toHaveLength(1);
  expect(container.textContent).not.toContain('Connect to shared daemon');
  expect(container.textContent).not.toContain('Trusted host links');
  vi.mocked(backend).mockResolvedValue(hostsSnapshot());
  const form = container.querySelector<HTMLFormElement>('form')!;
  const inputs = [...form.querySelectorAll<HTMLInputElement>('input')];
  await act(async () => {
    for (const [input, value] of [
      [inputs[0], 'team@team-box'],
      [inputs[1], '/home/team/repo'],
    ] as const) {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    }
  });
  await act(async () => {
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });
  // Adding a host checks it on the daemon first (the add sheet), and never
  // launches a separate shared-client window.
  expect(backend).toHaveBeenCalledWith(
    'host_check',
    expect.objectContaining({ host: 'team@team-box' }),
  );
  expect(invoke).toHaveBeenCalledExactlyOnceWith('retired_shared_profiles');
});

it('guides users who have saved retired shared-client profiles, including Tailscale SSH', async () => {
  vi.mocked(invoke).mockResolvedValue([
    { destination: 'team@shared-box', transport: 'ssh' },
    { destination: 'team@tailnet-box', transport: 'tailscale' },
  ]);
  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  const notice = container.querySelector('[data-retired-shared-profiles]');
  expect(notice).not.toBeNull();
  expect(notice?.getAttribute('role')).toBe('status');
  expect(container.querySelector('[role="alert"]')).toBeNull();
  const text = notice!.textContent!;
  expect(text).toContain('team@shared-box');
  expect(text).toContain('team@tailnet-box (Tailscale SSH)');
  expect(text).toContain('one-way shared hosts');
  expect(text).toContain('Tailscale SSH is no longer a separate transport option');
  expect(text).toContain('~/.ssh/config');
  expect(text).toContain('~/.local/share/river-pilot-shared-clients/v1');
  const options = [...container.querySelectorAll<HTMLOptionElement>('#ssh-hosts option')].map(
    (option) => option.value,
  );
  expect(options).toContain('team@shared-box');
  expect(options).toContain('team@tailnet-box');
});

it('omits Tailscale guidance for plain-SSH profiles and hides already-added destinations', async () => {
  vi.mocked(invoke).mockResolvedValue([
    { destination: 'team@shared-box', transport: 'ssh' },
    { destination: 'VM-DANA', transport: 'tailscale' },
  ]);
  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  const notice = container.querySelector('[data-retired-shared-profiles]');
  expect(notice).not.toBeNull();
  expect(notice!.textContent).toContain('team@shared-box');
  expect(notice!.textContent).not.toContain('VM-DANA');
  expect(notice!.textContent).not.toContain('Tailscale SSH is no longer');

  // Once every saved destination is configured as a host, no notice renders.
  vi.mocked(invoke).mockResolvedValue([{ destination: 'vm-dana', transport: 'tailscale' }]);
  await act(async () => root.render(<></>));
  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  expect(container.querySelector('[data-retired-shared-profiles]')).toBeNull();

  // A mock returning undefined or throwing synchronously never crashes the view.
  vi.mocked(invoke).mockImplementationOnce(() => undefined as never);
  await act(async () => root.render(<></>));
  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  expect(container.querySelector('[data-retired-shared-profiles]')).toBeNull();

  vi.mocked(invoke).mockImplementationOnce(() => {
    throw new Error('no tauri ipc');
  });
  await act(async () => root.render(<></>));
  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  expect(container.querySelector('[data-retired-shared-profiles]')).toBeNull();
});

it('disables outbound host additions on a shared daemon while keeping Remove clickable', async () => {
  vi.mocked(invoke).mockResolvedValue([
    { destination: 'team@tailnet-box', transport: 'tailscale' },
  ]);
  setHostsForTest({
    self: { id: 'team-id', name: 'team-box', shared: true },
    hosts: [
      {
        name: 'stray-host',
        state: 'incompatible',
        error: 'This daemon is in shared mode',
      },
    ],
    config: {
      defaultHost: '',
      hosts: [{ name: 'stray-host', workspace: '', command: [] }],
    },
  });
  vi.mocked(backend).mockImplementation(async (method) =>
    method === 'ssh_hosts' ? { hosts: [] } : hostsSnapshot(),
  );
  await act(async () =>
    root.render(<HostsSettings fail={fail} setAccess={vi.fn()} sharedDaemon />),
  );
  expect(container.querySelector('[data-retired-shared-profiles]')).toBeNull();
  expect(container.querySelector('[role="status"]')?.textContent).toContain(
    'Outbound host links are disabled',
  );
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'This daemon is in shared mode',
  );
  expect(container.textContent).toContain('refused');
  // This daemon is the shared one: its own row says so.
  expect(container.querySelector('tr .hosts-badge')?.textContent).toBe('shared');
  expect(container.querySelector<HTMLFormElement>('form')!.querySelector('button')!.disabled).toBe(
    true,
  );
  const strayRow = [...container.querySelectorAll('tr')].find((row) =>
    row.textContent?.includes('stray-host'),
  )!;
  const [makeDefault, reconnect, remove] = [...strayRow.querySelectorAll('button')];
  expect(makeDefault.disabled).toBe(true);
  expect(reconnect.disabled).toBe(true);
  expect(remove.disabled).toBe(false);
  await act(async () => {
    remove.click();
  });
  expect(backend).toHaveBeenCalledWith('remove_host', { host: 'stray-host' });
});

// The daemon's own refusal texts (`link::wire::shared_daemon_refusal`,
// `shared_peer_refusal`, and `too_old` in the daemon), which
// `the_shared_refusals_name_a_shared_daemon` pins on the daemon's side.
it("tells a shared daemon's refusal from a version one", async () => {
  const sharedDaemon = 'team-box is a shared daemon and does not accept trusted host links';
  const sharedPeer = 'team-peer is a shared daemon and cannot be linked as a trusted host';
  const outdated =
    'this river-pilot-daemon (daemon 0123456789abcdef) serves threads from several hosts, which this River Pilot is too old to tell apart; update River Pilot on old-box';
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [
      { name: 'team-box', state: 'incompatible', error: sharedDaemon },
      { name: 'team-peer', state: 'incompatible', error: sharedPeer },
      { name: 'old-box', state: 'incompatible', error: outdated },
    ],
    config: {
      defaultHost: '',
      hosts: ['team-box', 'team-peer', 'old-box'].map((name) => ({
        name,
        workspace: '',
        command: [],
      })),
    },
  });
  await act(async () => root.render(<HostsSettings fail={fail} setAccess={vi.fn()} />));
  const row = (name: string) =>
    [...container.querySelectorAll('tr')].find(
      (tr) => tr.querySelector('strong')?.textContent === name,
    )!;
  for (const [name, reason] of [
    ['team-box', sharedDaemon],
    ['team-peer', sharedPeer],
  ]) {
    expect(row(name).querySelector('[role="alert"]')?.textContent).toBe(reason);
    expect(row(name).textContent).toContain('refused');
    expect(row(name).textContent).not.toContain('needs an update');
    expect(row(name).textContent).not.toContain('Update River Pilot');
  }
  expect(row('old-box').querySelector('[role="alert"]')?.textContent).toBe(outdated);
  expect(row('old-box').textContent).toContain('needs an update');
  expect(row('old-box').textContent).toContain('Update River Pilot');
});

// A shared daemon is linked one way: its row says so, it takes no commands
// here, and a refusal of it (another host's id, say) is no version's.
it('marks a shared daemon’s row shared, with no commands setting, and its refusals refused', async () => {
  const identity =
    'shared host team@claimer claimed host id mac, which already owns cached replicas from another host; refusing connection';
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [
      { id: 'vm', name: 'vm-dana', state: 'connected', rttMs: 41 },
      { id: 'team-id', name: 'team@team-box', state: 'connected', shared: true },
      { name: 'team@claimer', state: 'incompatible', error: identity, shared: true },
    ],
    config: {
      defaultHost: '',
      hosts: ['vm-dana', 'team@team-box', 'team@claimer'].map((name) => ({
        name,
        workspace: '',
        command: [],
      })),
    },
  });
  await act(async () =>
    root.render(<HostsSettings fail={fail} access={{ hosts: {} }} setAccess={vi.fn()} />),
  );
  const row = (name: string) =>
    [...container.querySelectorAll('tr')].find(
      (tr) => tr.querySelector('strong')?.textContent === name,
    )!;
  expect(row('team@team-box').querySelector('.hosts-badge')?.textContent).toBe('shared');
  expect(row('vm-dana').querySelector('.hosts-badge')).toBeNull();
  expect(selects()).toEqual([['Commands from vm-dana', 'off']]);
  expect(row('team@claimer').textContent).toContain('refused');
  expect(row('team@claimer').textContent).not.toContain('Update River Pilot');
  // Laid out as a grid, the table still names its parts.
  const table = container.querySelector('table')!;
  expect(table.getAttribute('role')).toBe('table');
  expect(table.querySelector('tbody')!.getAttribute('role')).toBe('rowgroup');
  for (const tr of table.querySelectorAll('tr')) {
    expect(tr.getAttribute('role')).toBe('row');
    for (const td of tr.querySelectorAll('td')) expect(td.getAttribute('role')).toBe('cell');
  }
});

// A narrow Settings once clipped a row's buttons: the table laid out its
// columns at fixed, equal widths and hid what overflowed them. Its rows now
// sit in a grid whose host column keeps room for a few characters and
// shortens with an ellipsis, and whose actions wrap rather than overflow.
// `hosts.e2e.mjs` measures the real layout at a narrow window.
it('keeps every row’s actions unclipped and clickable: connected, offline and refused', async () => {
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  try {
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini' },
      hosts: [
        { id: 'team-id', name: 'team@team-box', state: 'connected', rttMs: 22 },
        { name: 'team@team-box-offline', state: 'reconnecting', error: 'ssh timed out' },
        {
          name: 'team@team-box-old',
          state: 'incompatible',
          error: 'protocol version mismatch on the remote host',
        },
      ],
      config: {
        defaultHost: '',
        hosts: ['team@team-box', 'team@team-box-offline', 'team@team-box-old'].map((name) => ({
          name,
          workspace: '/home/team/code/a-long-project-folder-name',
          command: [],
        })),
      },
    });
    vi.mocked(backend).mockImplementation(async (method) =>
      method === 'ssh_hosts' ? { hosts: [] } : hostsSnapshot(),
    );
    await act(async () =>
      root.render(<HostsSettings fail={fail} access={{ hosts: {} }} setAccess={vi.fn()} />),
    );
    const table = container.querySelector<HTMLTableElement>('table.hosts-settings-table')!;
    expect(getComputedStyle(table).tableLayout).not.toBe('fixed');
    expect(getComputedStyle(table.querySelector('tbody')!).display).toBe('grid');
    const rowOf = (name: string) =>
      container.querySelector<HTMLTableRowElement>(`tr[data-host="${name}"]`)!;
    for (const [host, update] of [
      ['team@team-box', false],
      ['team@team-box-offline', false],
      ['team@team-box-old', true],
    ] as const) {
      const row = rowOf(host);
      const name = row.querySelector<HTMLElement>('td.hosts-cell-host strong')!;
      expect(getComputedStyle(name).textOverflow).toBe('ellipsis');
      expect(name.title).toBe(host);
      const actions = row.querySelector<HTMLTableCellElement>('td.hosts-cell-actions')!;
      const shown = getComputedStyle(actions);
      expect(shown.overflow).not.toBe('hidden');
      expect(shown.textOverflow).not.toBe('ellipsis');
      expect(getComputedStyle(actions.querySelector('.hosts-actions')!).flexWrap).toBe('wrap');
      // The commands setting is with the actions, not a column of its own.
      expect(row.querySelectorAll('td')).toHaveLength(3);
      const buttons = [...actions.querySelectorAll('button')];
      expect(buttons.map((button) => button.textContent)).toEqual([
        ...(update ? ['Update River Pilot'] : []),
        'Make default',
        'Reconnect',
        'Remove',
      ]);
      expect(buttons.every((button) => !button.disabled)).toBe(true);
      const [makeDefault, reconnect, remove] = buttons.slice(update ? 1 : 0);
      await act(async () => {
        makeDefault.click();
        reconnect.click();
        remove.click();
      });
      expect(backend).toHaveBeenCalledWith('set_default_host', { host });
      expect(backend).toHaveBeenCalledWith('reconnect_host', { host });
      expect(backend).toHaveBeenCalledWith('remove_host', { host });
    }
    // The commands setting of the linked host sits in its actions cell.
    expect(
      rowOf('team@team-box')
        .querySelector('td.hosts-cell-actions select')
        ?.getAttribute('aria-label'),
    ).toBe('Commands from team@team-box');
  } finally {
    style.remove();
  }
});
