// @vitest-environment jsdom
/**
 * Settings' own Find (`find_in_chat` while Settings is open) takes the
 * keyboard to its search box, and counts only where that box did not have
 * it already (`openPlace`), by its key, the menu bar or the palette.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { Settings } from '../src/Settings';
import { runAction, send } from '../src/keys';
import { defaultConfig } from '../src/types';
import type { Updates } from '../src/UpdateControls';

vi.mock('../src/api', () => ({ act: vi.fn(async () => {}), backend: vi.fn() }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/PhoneSettings', () => ({ PhoneSettings: () => null }));
vi.mock('../src/HostsSettings', () => ({ HostsSettings: () => null }));

const updates: Updates = {
  status: null,
  open: false,
  setOpen: vi.fn(),
  failure: { shown: null, dismiss: vi.fn() },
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
beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  vi.mocked(backend).mockImplementation(async (method) => {
    if (method === 'web_search')
      return { configured: false, today: 0, dailyLimit: 10000, threadDailyLimit: 50 };
    if (method === 'worktree_directory') return '/fixture/worktrees';
    return { models: [], errors: [], sounds: [] };
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await act(async () =>
    root.render(
      <Settings
        config={defaultConfig}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={vi.fn()}
        fail={vi.fn()}
      />,
    ),
  );
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});
it.each(['key', 'menu', 'palette'] as const)(
  'does not count Find via %s when the empty Settings search already has focus',
  async (route) => {
    const box = container.querySelector<HTMLInputElement>('[aria-label="Search settings"]')!;
    expect(box.value).toBe('');
    expect(document.activeElement).toBe(box);
    await act(async () => {
      if (route === 'key')
        box.dispatchEvent(
          new KeyboardEvent('keydown', {
            key: 'f',
            metaKey: true,
            bubbles: true,
            cancelable: true,
          }),
        );
      else if (route === 'menu') send('find_in_chat');
      else runAction('find_in_chat');
    });
    expect(document.activeElement).toBe(box);
    expect(box.value).toBe('');
  },
);

it('focuses Settings search when Find is invoked while unfocused', async () => {
  const box = container.querySelector<HTMLInputElement>('[aria-label="Search settings"]')!;
  await act(async () => box.blur());
  expect(document.activeElement).not.toBe(box);
  await act(async () => runAction('find_in_chat'));
  expect(document.activeElement).toBe(box);
});
