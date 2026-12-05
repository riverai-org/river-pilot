// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import { Settings } from '../src/Settings';
import { defaultConfig } from '../src/types';
import type { Updates } from '../src/UpdateControls';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/PhoneSettings', () => ({ PhoneSettings: () => null }));

it('shows a host access choice at once while it saves', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.mocked(backend).mockResolvedValue({ models: [], errors: [], sounds: [], hosts: [] });
  vi.mocked(action).mockImplementation(() => new Promise(() => {}));
  setHostsForTest({
    self: { id: 'local', name: 'local' },
    hosts: [{ id: 'remote', name: 'remote', state: 'connected', inbound: true }],
    config: { defaultHost: '', hosts: [] },
  });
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
  } satisfies Updates;
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  // Settings opens on Hosts, scrolled to it; jsdom lays nothing out.
  Element.prototype.scrollIntoView = vi.fn();
  try {
    await act(async () =>
      root.render(
        <Settings
          config={{ ...defaultConfig, hostAccess: { hosts: {} } }}
          configPath="/fixture/config.toml"
          updates={updates}
          chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
          section="hosts"
          close={vi.fn()}
          fail={vi.fn()}
        />,
      ),
    );
    const select = container.querySelector<HTMLSelectElement>(
      '[aria-label="Commands from remote"]',
    )!;
    expect(select.value).toBe('off');
    await act(async () => {
      select.value = 'allow';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(action).toHaveBeenCalledWith({
      action: 'set_config',
      patch: { hostAccess: { hosts: { remote: 'allow' } } },
    });
    expect(select.value).toBe('allow');
  } finally {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  }
});
