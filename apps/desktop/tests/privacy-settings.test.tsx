// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import { Settings } from '../src/Settings';
import { defaultConfig, type Config } from '../src/types';
import type { Updates } from '../src/UpdateControls';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/RemoteControlSettings', () => ({ RemoteControlSettings: () => null }));
vi.mock('../src/HostsSettings', () => ({ HostsSettings: () => null }));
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
let root: ReturnType<typeof createRoot>;
const close = vi.fn();
const fail = vi.fn();

async function show(config: Config) {
  await act(async () => {
    root.render(
      <Settings
        config={config}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section={{ page: 'privacy' }}
        close={close}
        fail={fail}
      />,
    );
  });
}

function button(label: string, within: ParentNode = container) {
  const found = [...within.querySelectorAll('button')].find(
    (entry) => entry.textContent?.trim() === label,
  );
  if (!found) throw new Error(`no button "${label}"`);
  return found;
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.mocked(backend).mockResolvedValue({ models: [], errors: [], sounds: [] });
  vi.mocked(action).mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

it('shows no telemetry or usage controls, even when an older daemon sends telemetry fields', async () => {
  const fromOlderDaemon = {
    ...defaultConfig,
    telemetry: {
      metrics: true,
      traces: true,
      usage: true,
      endpoint: 'collector.example.com',
      usageSink: 'ab'.repeat(16),
    },
  } as Config;
  await show(fromOlderDaemon);
  expect(container.textContent).not.toMatch(/Mixpanel|telemetry|usage analytics|Usage data/i);
});

it('lists phones where data goes and what pairing keeps on this machine', async () => {
  await show(defaultConfig);
  const flows = [...container.querySelectorAll('.privacy-flows dt')].map((dt) => dt.textContent);
  expect(flows).toContain('Phones');
  const phones = () =>
    [...container.querySelectorAll('.privacy-flows dt')].find((dt) => dt.textContent === 'Phones')!
      .nextElementSibling!.textContent;
  expect(phones()).toContain('Off until you let phones connect');
  // No relay is named while phones are off.
  expect(phones()).not.toMatch(/relay/);
  expect(container.textContent).toContain(
    'the name it gave, whether it is an iPhone or Android, the model, system and app version it reports, how and from what address it last connected, the public address it reports for itself, and when it paired and was last active',
  );
  expect(container.textContent).toContain(
    'This list stays on this computer: it is never sent to linked hosts or anywhere else.',
  );

  // While phones are allowed, the relay they use is named.
  await show({
    ...defaultConfig,
    connections: { phones: true, relays: 'public', listen: 'all', port: 41641 },
  });
  expect(phones()).toContain(
    'this computer stays connected to one of n0.computer’s public relays, and a phone’s connection may start there or stay there. The relay sees both devices’ addresses and the timing of their traffic, never its content.',
  );

  // A daemon from before Iroh: phones connect straight to it, with no relay.
  const older = { ...defaultConfig };
  delete older.connections;
  await show(older);
  expect(phones()).toContain('straight to this computer');
  expect(phones()).not.toMatch(/relay/);
});

it('offers to delete all local history, behind a confirmation', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  await show({ ...defaultConfig, archiveDirectory: '/Users/ada/Dropbox/River Pilot' });
  await act(async () => button('Delete all local history…').click());
  const dialog = container.querySelector('[aria-labelledby="delete-history-title"]');
  expect(dialog).not.toBeNull();
  expect(dialog!.textContent).toContain('/Users/ada/Dropbox/River Pilot');
  expect(action).not.toHaveBeenCalledWith(
    expect.objectContaining({ action: 'delete_local_history' }),
  );
  await act(async () => button('Cancel', dialog!).click());
  expect(container.querySelector('[aria-labelledby="delete-history-title"]')).toBeNull();
  expect(backend).not.toHaveBeenCalledWith('delete_local_history', {});
});

it('offers a full reset, behind its own confirmation, asked with its scope', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  await show(defaultConfig);
  await act(async () => button('Full reset…').click());
  const dialog = container.querySelector('[aria-labelledby="delete-history-title"]');
  expect(dialog).not.toBeNull();
  expect(dialog!.textContent).toContain('Full reset');
  expect(dialog!.textContent).toContain('gets a new identity');
  await act(async () => button('Cancel', dialog!).click());
  expect(container.querySelector('[aria-labelledby="delete-history-title"]')).toBeNull();
});
