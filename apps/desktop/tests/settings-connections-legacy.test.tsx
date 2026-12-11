// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import { Settings, resolveSettingTarget, type SettingsSectionInput } from '../src/Settings';
import { defaultConfig, type Config } from '../src/types';
import type { Updates } from '../src/UpdateControls';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => []) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/ThirdPartyLicenses', () => ({ ThirdPartyLicenses: () => null }));

const updates: Updates = {
  status: null,
  open: false,
  setOpen: vi.fn(),
  dismiss: vi.fn(),
  saving: false,
  phase: 'idle',
  progress: null,
  busy: false,
  changingChannel: false,
  checking: false,
  checked: false,
  error: '',
  check: vi.fn(),
  setChannel: vi.fn(),
  install: vi.fn(),
  checksEnded: 0,
  failure: { shown: null, dismiss: vi.fn() },
  goingBack: null,
  goBack: vi.fn(),
  cancelGoBack: vi.fn(),
  restart: {
    sequence: null,
    failure: null,
    start: vi.fn(),
    cancel: vi.fn(),
    clearFailure: vi.fn(),
  },
};

let container: HTMLDivElement;
let root: Root;
const scrolled = vi.fn<(this: Element) => void>();

const configWithPhones: Config = {
  ...defaultConfig,
  connections: {
    phones: true,
    relays: 'public',
    listen: 'all',
    port: 41641,
  },
};

async function renderSettings(section: SettingsSectionInput, config: Config = configWithPhones) {
  await act(async () => {
    root.render(
      <Settings
        config={config}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section={section}
        close={vi.fn()}
        fail={vi.fn()}
      />,
    );
  });
}

function activeNavLabel() {
  return container.querySelector('.settings-nav button[aria-pressed="true"]')?.textContent?.trim();
}

function pageHeading() {
  return container.querySelector('.settings-head h3')?.textContent?.trim();
}

function searchBox() {
  return container.querySelector<HTMLInputElement>('[aria-label="Search settings"]')!;
}

async function typeSearch(query: string) {
  await act(async () => {
    const input = searchBox();
    input.focus();
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, query);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  setHostsForTest({
    self: { id: 'local', name: 'local-mac' },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
  });
  vi.mocked(backend).mockImplementation(async (method) => {
    if (method === 'hosts') {
      return {
        self: { id: 'local', name: 'local-mac' },
        hosts: [],
        config: { defaultHost: '', hosts: [] },
      };
    }
    if (method === 'linked_sign_ins') return { hosts: {} };
    if (method === 'ssh_hosts') return { hosts: [] };
    if (method === 'phones') {
      return {
        connections: configWithPhones.connections,
        endpoint: { state: 'ready', id: 'endpoint-1', port: 41641, addrs: [], missing: [] },
        phones: [],
      };
    }
    if (method === 'phone_addresses') return { addresses: [] };
    if (method === 'web_search')
      return { configured: false, today: 0, dailyLimit: 10_000, threadDailyLimit: 50 };
    return { models: [], errors: [], sounds: [] };
  });
  vi.mocked(action).mockResolvedValue(undefined);
  Element.prototype.scrollIntoView = function (this: Element) {
    scrolled.call(this);
  };
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  scrolled.mockReset();
  vi.resetAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('normalizes every legacy connections and hosts/phones target cleanly', () => {
  expect(resolveSettingTarget('connections')).toEqual({ page: 'hosts' });
  expect(resolveSettingTarget('hosts')).toEqual({ page: 'hosts' });
  expect(resolveSettingTarget('phones')).toEqual({ page: 'phones' });
  expect(resolveSettingTarget({ page: 'connections' })).toEqual({ page: 'hosts' });
  expect(resolveSettingTarget({ page: 'connections', group: 'Hosts' })).toEqual({ page: 'hosts' });
  expect(resolveSettingTarget({ page: 'connections', group: 'hosts' })).toEqual({ page: 'hosts' });
  expect(resolveSettingTarget({ page: 'connections', group: 'Phones' })).toEqual({
    page: 'phones',
  });
  expect(resolveSettingTarget({ page: 'connections', group: '  phones ' })).toEqual({
    page: 'phones',
  });
  expect(resolveSettingTarget({ page: 'hosts', group: 'Hosts' })).toEqual({ page: 'hosts' });
  expect(resolveSettingTarget({ page: 'phones', group: 'Phones' })).toEqual({ page: 'phones' });
  expect(resolveSettingTarget({ page: 'agent', group: 'Memory' })).toEqual({
    page: 'agent',
    group: 'Memory',
  });
});

it('lands every legacy connections deep link on the right section, both on open and while open', async () => {
  const cases: Array<{
    section: SettingsSectionInput;
    expectedNav: 'Hosts' | 'Phones';
    selector: string;
  }> = [
    { section: 'connections', expectedNav: 'Hosts', selector: '.hosts-settings-table' },
    { section: 'hosts', expectedNav: 'Hosts', selector: '.hosts-settings-table' },
    { section: 'phones', expectedNav: 'Phones', selector: '[data-search="connections.phones"]' },
    { section: { page: 'connections' }, expectedNav: 'Hosts', selector: '.hosts-settings-table' },
    {
      section: { page: 'connections', group: 'Hosts' },
      expectedNav: 'Hosts',
      selector: '.hosts-settings-table',
    },
    {
      section: { page: 'connections', group: 'Phones' },
      expectedNav: 'Phones',
      selector: '[data-search="connections.phones"]',
    },
    {
      section: { page: 'hosts', group: 'Hosts' },
      expectedNav: 'Hosts',
      selector: '.hosts-settings-table',
    },
    {
      section: { page: 'phones', group: 'Phones' },
      expectedNav: 'Phones',
      selector: '[data-search="connections.phones"]',
    },
  ];

  // Fresh open for each legacy link.
  for (const entry of cases) {
    scrolled.mockClear();
    await act(async () => {
      root.unmount();
      root = createRoot(container);
    });
    await renderSettings(entry.section);
    expect(activeNavLabel(), JSON.stringify(entry.section)).toBe(entry.expectedNav);
    expect(pageHeading(), JSON.stringify(entry.section)).toBe(entry.expectedNav);
    expect(container.querySelector(entry.selector), JSON.stringify(entry.section)).not.toBeNull();
    expect(scrolled).toHaveBeenCalled();
  }

  // Deep link arriving while Settings is already open and mid-search clears search and turns to Phones, then Hosts.
  await renderSettings('general');
  await typeSearch('theme');
  expect(searchBox().value).toBe('theme');
  await renderSettings({ page: 'connections', group: 'Phones' });
  expect(searchBox().value).toBe('');
  expect(activeNavLabel()).toBe('Phones');
  expect(container.querySelector('[data-search="connections.phones"]')).not.toBeNull();

  await renderSettings({ page: 'connections', group: 'Hosts' });
  expect(activeNavLabel()).toBe('Hosts');
  expect(container.querySelector('.hosts-settings-table')).not.toBeNull();
});

it('keeps Settings search landing on Hosts and Phones for legacy "connections" and feature queries', async () => {
  await renderSettings('general');

  // Searching the retired "connections" page name surfaces both Hosts and Phones.
  await typeSearch('connections');
  const navCounts = Object.fromEntries(
    [...container.querySelectorAll<HTMLButtonElement>('.settings-nav button')].map((button) => [
      button.childNodes[0]?.textContent?.trim() ?? '',
      !button.disabled,
    ]),
  );
  expect(navCounts.Hosts).toBe(true);
  expect(navCounts.Phones).toBe(true);

  // Clicking the Phones search heading clears search and opens the Phones page.
  const phonesHeading = container.querySelector<HTMLButtonElement>(
    '.settings-page[data-page="phones"] .settings-heading button',
  );
  expect(phonesHeading).not.toBeNull();
  await act(async () => phonesHeading!.click());
  expect(searchBox().value).toBe('');
  expect(activeNavLabel()).toBe('Phones');
  expect(container.querySelector('[data-search="connections.phones"]')).not.toBeNull();

  // Searching a phone config key (`connections.relays`) matches Phones and lands there.
  await typeSearch('connections.relays');
  const relayHeading = container.querySelector<HTMLButtonElement>(
    '.settings-page[data-page="phones"] .settings-heading button',
  );
  expect(relayHeading).not.toBeNull();
  await act(async () => relayHeading!.click());
  expect(activeNavLabel()).toBe('Phones');

  // Searching an SSH host phrase lands on Hosts.
  await typeSearch('ssh destination');
  const hostsHeading = container.querySelector<HTMLButtonElement>(
    '.settings-page[data-page="hosts"] .settings-heading button',
  );
  expect(hostsHeading).not.toBeNull();
  await act(async () => hostsHeading!.click());
  expect(activeNavLabel()).toBe('Hosts');
  expect(container.querySelector('.hosts-settings-table')).not.toBeNull();
});

it('routes Privacy flow links and the Hosts Iroh cross-link directly to Hosts and Phones', async () => {
  await renderSettings({ page: 'privacy' });
  expect(container.textContent).toContain(
    'Revoking a phone in Settings → Phones deletes its entry.',
  );
  expect(container.textContent).not.toContain('Settings → Connections');

  const flowButton = (label: string) =>
    [...container.querySelectorAll<HTMLButtonElement>('.privacy-flows dt button')].find(
      (button) => button.textContent?.trim() === label,
    )!;

  await act(async () => flowButton('Phones').click());
  expect(activeNavLabel()).toBe('Phones');
  expect(container.querySelector('[data-search="connections.phones"]')).not.toBeNull();

  await renderSettings({ page: 'privacy' });
  await act(async () => flowButton('Hosts').click());
  expect(activeNavLabel()).toBe('Hosts');
  expect(container.querySelector('.hosts-settings-table')).not.toBeNull();
  // Without Iroh host links configured, Hosts shows no Iroh cross-link.
  expect(container.textContent).not.toContain('Host links over Iroh share');

  // With an Iroh host link configured, Hosts cross-links to Phones for shared relay/network settings.
  const withIroh = {
    self: { id: 'local', name: 'local-mac' },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
    irohHosts: {
      endpoint: 'a'.repeat(64),
      sshPort: 22,
      allow: [{ endpoint: 'b'.repeat(64), name: 'workstation', addedAt: '2026-12-10T00:00:00Z' }],
      dial: [],
    },
  };
  vi.mocked(backend).mockImplementation(async (method) => {
    if (method === 'hosts') return withIroh;
    if (method === 'linked_sign_ins') return { hosts: {} };
    if (method === 'ssh_hosts') return { hosts: [] };
    if (method === 'phones') {
      return {
        connections: configWithPhones.connections,
        endpoint: { state: 'ready', id: 'endpoint-1', port: 41641, addrs: [], missing: [] },
        phones: [],
      };
    }
    if (method === 'phone_addresses') return { addresses: [] };
    return { models: [], errors: [], sounds: [] };
  });
  await act(async () => {
    setHostsForTest(withIroh);
  });
  const phonesLink = [
    ...container.querySelectorAll<HTMLButtonElement>('.settings-body button.link'),
  ].find((button) => button.textContent?.trim() === 'Phones');
  expect(phonesLink).toBeDefined();
  await act(async () => phonesLink!.click());
  expect(activeNavLabel()).toBe('Phones');
});
