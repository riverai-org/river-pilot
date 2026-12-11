// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import { Settings } from '../src/Settings';
import { SETTINGS_INDEX, type SettingTarget } from '../src/settingsIndex';
import { defaultConfig } from '../src/types';
import type { Updates } from '../src/UpdateControls';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/PhoneSettings', () => ({ PhoneSettings: () => null }));
vi.mock('../src/HostsSettings', () => ({ HostsSettings: () => null }));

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
const scrolled = vi.fn<(this: Element) => void>();

async function show(section: 'general' | SettingTarget) {
  await act(async () => {
    root.render(
      <Settings
        config={defaultConfig}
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

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  vi.mocked(backend).mockResolvedValue({ models: [], errors: [], sounds: [] });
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
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

/** The titled groups a page shows, leaving out groups inside groups. */
const groups = (page: string) =>
  [
    ...container.querySelectorAll<HTMLElement>(
      `.settings-page[data-page="${page}"] .settings-group`,
    ),
  ]
    .filter((group) => !group.parentElement?.closest('.settings-group') && group.dataset.group)
    .map((group) => group.dataset.group);
const revealed = () => scrolled.mock.contexts.map((group) => (group as HTMLElement).dataset.group);
/** Each provider set up is a group of the Providers page named after it, which no index can list. */
const providerGroups = new Set(
  defaultConfig.providers.map((provider) => provider.name || provider.id),
);

it('the index names every page and group Settings shows', async () => {
  await show('general');
  const navLabels = [...container.querySelectorAll('.settings-nav button')].map((b) =>
    b.textContent?.trim(),
  );
  expect(navLabels).toEqual([
    'General',
    'Appearance',
    'Agent',
    'Providers',
    'Hosts',
    'Phones',
    'Sharing',
    'Privacy',
    'Keyboard',
    'About',
  ]);
  for (const { page, label, groups: indexed } of SETTINGS_INDEX) {
    const tab = [...container.querySelectorAll('button')].find(
      (button) => button.textContent === label,
    );
    expect(tab, label).toBeDefined();
    await act(async () => tab!.click());
    const shown = groups(page).filter(
      (group) => page !== 'endpoints' || !providerGroups.has(group!),
    );
    expect(shown.length, label).toBe(new Set(shown).size);
    // The index may name a group this configuration hides, never the reverse.
    expect(indexed, label).toEqual(expect.arrayContaining(shown));
  }
});

it('opens on a group of another page and scrolls to it', async () => {
  await show({ page: 'agent', group: 'Memory' });
  expect(groups('agent')).toContain('Memory');
  expect(groups('general')).toEqual([]);
  expect(revealed()).toEqual(['Memory']);
});

it('turns to a group chosen while it is open, ending a search', async () => {
  await show('general');
  const search = container.querySelector<HTMLInputElement>('.settings-search input')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      search,
      'theme',
    );
    search.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(search.value).toBe('theme');
  await show({ page: 'agent', group: 'Sidebar' });
  expect(search.value).toBe('');
  expect(groups('agent')).toContain('Sidebar');
  expect(revealed()).toEqual(['Sidebar']);
  // The same page again still scrolls.
  await show({ page: 'agent', group: 'Permissions' });
  expect(revealed()).toEqual(['Sidebar', 'Permissions']);
});
