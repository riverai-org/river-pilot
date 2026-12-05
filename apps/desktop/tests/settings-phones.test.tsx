// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import type { SetConnection } from '../src/PhoneSettings';
import { Settings } from '../src/Settings';
import { defaultConfig, type Config, type ConnectionsConfig } from '../src/types';
import type { Updates } from '../src/UpdateControls';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string) => {
    throw new Error(`no host for ${command}`);
  }),
}));
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/HostsSettings', () => ({ HostsSettings: () => null }));

/** What Settings hands Phones each time it draws it. */
interface Drawn {
  connections: ConnectionsConfig | undefined;
  moving?: string;
  moved?: boolean;
  setConnection: SetConnection;
  setPhone(key: string, value: unknown): void;
}
const drawn = vi.hoisted(() => [] as Drawn[]);
vi.mock('../src/PhoneSettings', () => ({
  PhoneSettings: (props: Drawn) => {
    drawn.push(props);
    return null;
  },
}));

const updates = {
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
} as Updates;
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.mocked(backend).mockResolvedValue({ models: [], errors: [], sounds: [] });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  drawn.length = 0;
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

async function show(config: Config, page: 'connections' | 'privacy' = 'connections') {
  await act(async () =>
    root.render(
      <Settings
        config={config}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section={{ page }}
        close={vi.fn()}
        fail={vi.fn()}
      />,
    ),
  );
}

const latest = () => drawn.at(-1)!;

it('shows connections.toml with its edits, and saves each one to its own patch', async () => {
  const pending = new Promise<void>(() => {});
  vi.mocked(action).mockReturnValue(pending);
  await show({
    ...defaultConfig,
    connections: { phones: true, relays: 'public', lookup: 'public', listen: 'all', port: 41641 },
  });
  expect(latest().connections).toEqual({
    phones: true,
    relays: 'public',
    lookup: 'public',
    listen: 'all',
    port: 41641,
  });
  await act(async () => {
    latest().setConnection('relays', ['https://relay.example.com']);
  });
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { connections: { relays: ['https://relay.example.com'] } },
  });
  // A setting returned to its default shows as the default while it saves.
  await act(async () => {
    latest().setConnection('lookup', null);
  });
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { connections: { lookup: null } },
  });
  expect(latest().connections).toEqual({
    phones: true,
    relays: ['https://relay.example.com'],
    listen: 'all',
    port: 41641,
  });
  await act(async () => {
    latest().setConnection('portMapping', true);
  });
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { connections: { portMapping: true } },
  });
  expect(latest().connections?.portMapping).toBe(true);
  await act(async () => {
    latest().setConnection('portMapping', false);
  });
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { connections: { portMapping: false } },
  });
  expect(latest().connections?.portMapping).toBe(false);
});

it('reads a computer with no connections.toml as the defaults, and an older daemon as none', async () => {
  await show({ ...defaultConfig, connections: null });
  expect(latest().connections).toEqual({
    phones: false,
    relays: 'public',
    listen: 'all',
    port: 0,
  });
  expect(latest().moving).toBeUndefined();
  expect(latest().moved).toBe(false);
  // Moved from wss://, whatever it named: Phones hears so.
  await show({
    ...defaultConfig,
    connections: { phones: true, relays: 'public', listen: 'all', port: 41641, portMapping: false },
    phonesMoved: true,
  });
  expect(latest().moved).toBe(true);
  // A fresh install with a phones.toml an older window's "off" wrote: D1
  // says it never moved, and Phones hears no move whatever phones.toml says.
  await show({
    ...defaultConfig,
    phones: { enabled: false, address: '0.0.0.0', port: 8722 },
    connections: { phones: true, relays: 'public', listen: 'all', port: 41641, portMapping: false },
    phonesMoved: false,
  });
  expect(latest().moved).toBe(false);
  expect(latest().moving).toBeUndefined();
  const older: Config = { ...defaultConfig };
  delete older.connections;
  await show(older);
  expect(latest().connections).toBeUndefined();
});

it('shows the move from wss:// as under way, with its switch on phones.toml', async () => {
  // The save stays under way: what shows is the edit.
  vi.mocked(action).mockReturnValue(new Promise<void>(() => {}));
  const moving: Config = {
    ...defaultConfig,
    phones: { enabled: true, address: 'mac.tail1234.ts.net', port: 8722 },
    connections: null,
    phonesMoving: 'mac.tail1234.ts.net',
  };
  await show(moving);
  expect(latest().moving).toBe('mac.tail1234.ts.net');
  await act(async () => {
    latest().setPhone('enabled', false);
  });
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { phones: { enabled: false } },
  });
  // Off, the move still waits: the daemon says so, not the switch.
  expect(latest().moving).toBe('mac.tail1234.ts.net');
  // An empty address is still a move that waits, in Phones and in Privacy.
  const empty: Config = {
    ...moving,
    phones: { enabled: false, address: '', port: 8722 },
    phonesMoving: '',
  };
  await show(empty);
  expect(latest().moving).toBe('');
  await show(empty, 'privacy');
  expect(
    [...container.querySelectorAll('.privacy-flows dt')].find((dt) => dt.textContent === 'Phones')!
      .nextElementSibling!.textContent,
  ).toContain('once you turn them on and this computer’s address can be found');
  await show(moving);
  // A fresh install has no move to wait for, phones.toml's defaults or not.
  await show({ ...defaultConfig, connections: null, phonesMoving: null });
  expect(latest().moving).toBeUndefined();

  await show(moving, 'privacy');
  const flow = [...container.querySelectorAll('.privacy-flows dt')].find(
    (dt) => dt.textContent === 'Phones',
  )!.nextElementSibling!.textContent;
  expect(flow).toContain('straight to this computer over the older connection');
  expect(flow).not.toMatch(/Off until|relay/);
  // Off while it waits: nothing connects until they are on again.
  await show({ ...moving, phones: { ...moving.phones!, enabled: false } }, 'privacy');
  expect(
    [...container.querySelectorAll('.privacy-flows dt')].find((dt) => dt.textContent === 'Phones')!
      .nextElementSibling!.textContent,
  ).toMatch(/^Off until you let phones connect/);
});

it('hands Phones the daemon’s refusal of a change, to say beside it', async () => {
  const refused = new Error(
    'Phones are still moving to the new connection (waiting for mac.tail1234.ts.net to resolve). Phones on the older app keep working.',
  );
  vi.mocked(action).mockRejectedValue(refused);
  await show({ ...defaultConfig, connections: null });
  const failed = vi.fn();
  await act(async () => {
    latest().setConnection('phones', true, failed);
  });
  expect(failed).toHaveBeenCalledWith(refused);
});

it('on a daemon running closed, hands Phones the closed values and the refusal of a change', async () => {
  // River Pilot's settings did not load, so the daemon runs closed
  // and sends Config::closed(): phones off, no connections.toml, no move.
  const closed = new Error(
    'River Pilot could not read its settings, so this one stays as you saved it. Fix the file River Pilot names and restart River Pilot to change it.',
  );
  vi.mocked(action).mockRejectedValue(closed);
  await show({
    ...defaultConfig,
    phones: { enabled: false, address: '', port: 8722 },
    connections: null,
  });
  expect(latest().connections).toEqual({ phones: false, relays: 'public', listen: 'all', port: 0 });
  expect(latest().moving).toBeUndefined();
  expect(latest().moved).toBe(false);
  const failed = vi.fn();
  await act(async () => {
    latest().setConnection('phones', true, failed);
  });
  // The save goes to connections, which the closed daemon refuses as it does
  // every setting it shows closed; Phones says why, and Settings keeps the
  // change unsaved as for any other refused one.
  expect(vi.mocked(action)).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { connections: expect.objectContaining({ phones: true }) },
  });
  expect(failed).toHaveBeenCalledWith(closed);
  expect(container.textContent).toContain('Couldn’t save a change. Done tries again.');
});

it('names the relay phones use in “Where your data goes” while they are allowed', async () => {
  await show(
    {
      ...defaultConfig,
      connections: { phones: true, relays: 'public', listen: 'all', port: 41641 },
    },
    'privacy',
  );
  expect(container.textContent).toContain(
    'While phones are allowed, this computer stays connected to one of n0.computer’s public relays',
  );
  expect(container.textContent).not.toContain('River Pilot runs no relay');
  await show({ ...defaultConfig, connections: null }, 'privacy');
  expect(container.textContent).not.toContain('public relays');
});
