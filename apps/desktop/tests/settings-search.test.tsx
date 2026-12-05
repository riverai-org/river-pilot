// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import { Settings } from '../src/Settings';
import { applySearch, fold, searchTerms } from '../src/settingsSearch';
import { defaultConfig, type Config } from '../src/types';
import type { Updates } from '../src/UpdateControls';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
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
const close = vi.fn();
const scrolled = vi.fn();
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
/** Whether the host reports a saved Serper key and whether saving it fails. */
let serperKey: boolean;
let serperSaveFails: boolean;

async function render(config: Config = defaultConfig) {
  await act(async () => {
    root.render(
      <Settings
        config={config}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={close}
        fail={vi.fn()}
      />,
    );
  });
}

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  vi.mocked(backend).mockImplementation(async (method) => {
    if (method === 'web_search')
      return { configured: serperKey, today: 0, dailyLimit: 10_000, threadDailyLimit: 50 };
    if (method === 'web_search_set_key') {
      if (serperSaveFails) throw new Error('fixture denied');
      serperKey = true;
      return { configured: true, today: 0, dailyLimit: 10_000, threadDailyLimit: 50 };
    }
    if (method === 'worktree_directory') return '/fixture/worktrees';
    return { models: [], errors: [], sounds: [] };
  });
  vi.mocked(action).mockResolvedValue(undefined);
  serperKey = false;
  serperSaveFails = false;
  Element.prototype.scrollIntoView = function (this: Element) {
    scrolled(this);
  };
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await render();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const box = () => container.querySelector<HTMLInputElement>('[aria-label="Search settings"]')!;

/** Types `query` into the search box, as a person does. */
async function search(query: string) {
  await act(async () => {
    box().focus();
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(box(), query);
    box().dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function key(target: EventTarget, init: KeyboardEventInit) {
  await act(async () => {
    target.dispatchEvent(
      new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }),
    );
  });
}

/** The picture choices search shows, by their names. */
function tiles() {
  return [...container.querySelectorAll('.settings-body [role="radiogroup"].choice-tiles')]
    .filter((group) => !group.closest('[data-search-hidden]'))
    .map((group) => group.getAttribute('aria-label'));
}

/** The labels search shows, by their text. */
function shown() {
  return [...container.querySelectorAll('.settings-body label')]
    .filter((label) => !label.closest('[data-search-hidden]'))
    .map((label) => label.textContent?.trim());
}

const status = () => container.querySelector('.settings-body > [role="status"]')?.textContent;

function page(name: string) {
  return [...container.querySelectorAll<HTMLButtonElement>('.settings-nav button')].find((button) =>
    button.textContent?.startsWith(name),
  )!;
}

it('folds case and accents and splits the query into words', () => {
  expect(fold('Résumé ÉCOLE')).toBe('resume ecole');
  expect(searchTerms('  Mirror  panes mirror ')).toEqual(['mirror', 'panes']);
});

it('opens with the search box focused and shows one page until something is typed', () => {
  expect(document.activeElement).toBe(box());
  expect(container.querySelectorAll('.settings-page')).toHaveLength(1);
  expect(page('General').getAttribute('aria-pressed')).toBe('true');
  expect(status()).toBeUndefined();
});

it('finds the appearance settings by what they change', async () => {
  await search('zoom');
  expect(page('Appearance').textContent).toBe('Appearance1');
  expect(
    container.querySelector('.settings-group[data-group="Text"]:not([data-search-hidden])'),
  ).not.toBeNull();
  await search('dark');
  expect(page('Appearance').textContent).toBe('Appearance1');
  expect(tiles()).toEqual(['Mode']);
  await search('sakura');
  expect(
    container.querySelector('.settings-group[data-group="Theme"]:not([data-search-hidden])'),
  ).not.toBeNull();
});

it('shows the matching settings from every page, with a count per page', async () => {
  await search('mirror');
  // The archive's description says threads are mirrored there.
  expect(tiles()).toEqual(['Thread list']);
  expect(shown()).toEqual(['Archive folder', 'Mirror layout']);
  expect(status()).toBe('3 settings match “mirror”');
  expect(page('Appearance').textContent).toBe('Appearance1');
  expect(page('Privacy').textContent).toBe('Privacy1');
  expect(page('Keyboard').textContent).toBe('Keyboard1');
  expect(page('Agent').disabled).toBe(true);
  expect(page('General').disabled).toBe(true);
  expect(page('General').getAttribute('aria-pressed')).toBe('false');
  const headings = [...container.querySelectorAll('.settings-heading')].filter(
    (heading) => !heading.closest('[data-search-hidden]'),
  );
  expect(headings.map((heading) => heading.textContent)).toEqual([
    'Appearance›Layout',
    'Privacy›Data on this machine',
    'Keyboard',
  ]);
});

it('needs every word, in any order, ignoring case and accents', async () => {
  await search('PANES mïrror');
  expect(tiles()).toEqual(['Thread list']);
  expect(shown()).toEqual([]);
  expect(status()).toBe('1 setting matches “PANES mïrror”');
});

it('matches a heading for every setting under it', async () => {
  await search('notifications turn');
  expect(shown()).toEqual(['When a turn fails']);
});

it('finds a setting by its config key or its shortcut', async () => {
  await search('keepAwake');
  expect(shown()).toEqual(['Keep the computer awake while agents work']);
  await search('⌘⇧M');
  expect(shown()).toEqual(['Mirror layout']);
});

it('says when nothing matches', async () => {
  await search('qwertyuiop');
  expect(shown()).toEqual([]);
  expect(status()).toContain('No settings match “qwertyuiop”');
  expect(container.querySelectorAll('.settings-page:not([data-search-hidden])')).toHaveLength(0);
});

it('keeps each result a working control', async () => {
  await search('mirror');
  const right = [
    ...container.querySelectorAll<HTMLButtonElement>('[aria-label="Thread list"] [role="radio"]'),
  ].find((tile) => tile.textContent === 'Right')!;
  await act(async () => right.click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { layout: { mirror: true } },
  });
});

it('clears the search on Escape, and closes on the next', async () => {
  await search('mirror');
  await key(box(), { key: 'Escape' });
  expect(box().value).toBe('');
  expect(close).not.toHaveBeenCalled();
  expect(container.querySelectorAll('.settings-page')).toHaveLength(1);
  await key(box(), { key: 'Escape' });
  expect(close).toHaveBeenCalledOnce();
});

it('moves from the search box to the first result', async () => {
  await search('effort');
  await key(box(), { key: 'ArrowDown' });
  expect(document.activeElement).toBe(
    [...container.querySelectorAll('label')]
      .find((label) => label.querySelector('span')?.textContent === 'Reasoning effort')!
      .querySelector('select'),
  );
});

it('opens a result’s page at its group from the heading', async () => {
  await search('warpStyling');
  const heading = [...container.querySelectorAll<HTMLButtonElement>('.settings-heading button')]
    .filter((button) => !button.closest('[data-search-hidden]'))
    .map((button) => button)[0];
  expect(heading.textContent).toBe('Agent›Sidebar');
  await act(async () => heading.click());
  expect(box().value).toBe('');
  expect(page('Agent').getAttribute('aria-pressed')).toBe('true');
  expect(scrolled).toHaveBeenCalledExactlyOnceWith(
    container.querySelector('.settings-group[data-group="Sidebar"]'),
  );
  expect(document.activeElement).toBe(box());
});

it('focuses the search box with the find shortcut', async () => {
  await act(async () => box().blur());
  await key(window, { key: 'f', metaKey: true });
  expect(document.activeElement).toBe(box());
});

/** The visible controls of a search, as the down arrow reaches them. */
async function first() {
  await key(box(), { key: 'ArrowDown' });
  return document.activeElement as HTMLElement;
}

it('shows one setting of a section that holds several', async () => {
  await search('onFailed');
  expect(shown()).toEqual(['When a turn fails']);
  expect(status()).toBe('1 setting matches “onFailed”');
  expect((await first()).closest('label')?.textContent).toBe('When a turn fails');

  await search('serperFallback');
  expect(shown()).toEqual(['Other models use Serper when an API key is saved']);
  expect((await first()).getAttribute('type')).toBe('checkbox');
});

it('searches each provider row as its own nested group', async () => {
  await search('anthropic');
  const rows = [...container.querySelectorAll<HTMLElement>('.provider-row')];
  expect(rows.length).toBeGreaterThanOrEqual(2);
  const shownProviders = rows
    .filter((row) => !row.closest('[data-search-hidden]'))
    .map((row) => row.dataset.provider);
  expect(shownProviders).toEqual(['anthropic']);
});

it('finds controls by the config keys they save', async () => {
  for (const [query, label] of [
    ['defaultWorkspace', 'Default working folder'],
    ['worktrees.branchPrefix', 'Branch prefix for new worktrees'],
  ]) {
    await search(query);
    expect(shown()).toEqual([label]);
  }
  await render({
    ...defaultConfig,
    providers: [{ ...defaultConfig.providers[0], credential: 'token', tokenId: 'id-1' }],
  });
  await search('providers.openai.credential');
  expect(shown()).toEqual(['KeyStoredReplace']);
});

it('leaves a find shortcut without modifiers to typing', async () => {
  await render({ ...defaultConfig, keys: { find_in_chat: 'f' } });
  const archive = container.querySelector<HTMLInputElement>(
    '[data-search="worktrees.branchPrefix"]',
  )!;
  await act(async () => archive.focus());
  const typed = new KeyboardEvent('keydown', { key: 'f', bubbles: true, cancelable: true });
  await act(async () => archive.dispatchEvent(typed));
  expect(typed.defaultPrevented).toBe(false);
  expect(document.activeElement).toBe(archive);
  await act(async () => archive.blur());
  await key(window, { key: 'f' });
  expect(document.activeElement).toBe(box());
});

it('keeps a failed form’s error in sight with the form', async () => {
  serperSaveFails = true;
  await search('serper');
  const input = container.querySelector<HTMLInputElement>(
    'section[aria-label="Web search"] input[type="password"]',
  )!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      input,
      'secret-key',
    );
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  const form = input.closest('form')!;
  await act(async () => form.requestSubmit());
  const error = [...container.querySelectorAll('[role="alert"]')].find((alert) =>
    alert.textContent?.includes('fixture denied'),
  )!;
  expect(form.closest('[data-search-hidden]')).toBeNull();
  expect(error.closest('[data-search-hidden]')).toBeNull();
});

it('keeps a standalone non-matching alert visible while another setting in its group matches', () => {
  const host = document.createElement('div');
  host.innerHTML = `
    <div class="settings-page" data-page="privacy" data-label="Privacy">
      <section class="settings-group" data-group="Usage data">
        <label><input type="checkbox" /><span>Share performance metrics</span></label>
        <label><input type="checkbox" /><span>Unrelated option</span></label>
        <div role="alert"><p>Connection error</p></div>
      </section>
    </div>
  `;
  const { results } = applySearch(host, 'metrics');
  expect(results.total).toBe(1);
  const [metricsLabel, unrelatedLabel] = host.querySelectorAll('label');
  const alert = host.querySelector('[role="alert"]')!;
  expect(metricsLabel.hasAttribute('data-search-hidden')).toBe(false);
  expect(unrelatedLabel.hasAttribute('data-search-hidden')).toBe(true);
  expect(alert.hasAttribute('data-search-hidden')).toBe(false);
});

const label = (text: string) =>
  [...container.querySelectorAll('label')].find((element) =>
    element.textContent?.startsWith(text),
  )!;
const clickButton = async (text: string) => {
  const target = [...container.querySelectorAll('button')].find(
    (button) => button.textContent === text,
  )!;
  await act(async () => target.click());
};
const visible = (element: Element) => element.closest('[data-search-hidden]') === null;

it('keeps a result in place while it turns into its editor', async () => {
  serperKey = true;
  await render({
    ...defaultConfig,
    providers: [{ ...defaultConfig.providers[0], credential: 'token', tokenId: 'id-1' }],
  });
  await search('replace');
  await clickButton('Replace');
  const token = container.querySelector<HTMLInputElement>(
    'label[data-search="providers.openai.credential"] input[type="password"]',
  )!;
  expect(visible(token)).toBe(true);
  expect(document.activeElement).toBe(token);

  await search('replace key');
  await clickButton('Replace key');
  const key = container.querySelector('section[aria-label="Web search"] input[type="password"]')!;
  expect(visible(key)).toBe(true);
});

it('shows the field a matching choice reveals', async () => {
  await search('worktree location');
  const select = label('New worktree location').querySelector('select')!;
  await act(async () => {
    select.value = 'custom';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(visible(label('Worktree parent directory'))).toBe(true);
  // The field is part of the choice, also for a query typed afresh.
  await search('worktree locations');
  await search('worktree location');
  expect(visible(label('Worktree parent directory'))).toBe(true);
});

it('keeps an editor that replaces a matching row, and completes the replacement', async () => {
  serperKey = true;
  // Web search reads the host's status when it mounts.
  await act(async () => root.render(null));
  await render();
  await search('replace key');
  await clickButton('Replace key');
  const keyInput = container.querySelector<HTMLInputElement>(
    'section[aria-label="Web search"] input[type="password"]',
  )!;
  expect(visible(keyInput)).toBe(true);
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      keyInput,
      'new-serper-key',
    );
    keyInput.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await clickButton('Save key');
  expect(backend).toHaveBeenCalledWith('web_search_set_key', {
    key: 'new-serper-key',
  });
});

it('focuses a token field only when Replace opens it', async () => {
  await render({
    ...defaultConfig,
    providers: [{ ...defaultConfig.providers[0], credential: 'token', tokenId: 'id-1' }],
  });
  await search('replace');
  await clickButton('Replace');
  expect(document.activeElement).toBe(
    container.querySelector(
      'label[data-search="providers.openai.credential"] input[type="password"]',
    ),
  );
  await key(document.activeElement!, { key: 'Escape' });
  expect(box().value).toBe('');
  await search('token');
  expect(document.activeElement).toBe(box());
});

it('keeps every label’s text in an element, where WebKit paints its marks', async () => {
  // WebKit paints no highlight on text that sits directly in a label beside a
  // block-level or grid-placed control. Searching shows every page.
  await search('e');
  const bare = [...container.querySelectorAll('.settings-body label')].flatMap((label) =>
    [...label.childNodes]
      .filter((node) => node.nodeType === Node.TEXT_NODE && node.textContent?.trim())
      .map((node) => node.textContent),
  );
  expect(bare).toEqual([]);
});

it('finds the Serper key under web search, its old pane’s name', async () => {
  await search('web search');
  const form = container.querySelector('section[aria-label="Web search"] .web-search-key');
  expect(form).not.toBeNull();
  expect(form!.closest('[data-search-hidden]')).toBeNull();
});

it('opens a link’s group on the page that shows, as on another page', async () => {
  await act(async () => page('Privacy').click());
  scrolled.mockClear();
  const archive = [...container.querySelectorAll<HTMLButtonElement>('.privacy-flows button')].find(
    (button) => button.textContent === 'Archive',
  )!;
  await act(async () => archive.click());
  expect(page('Privacy').getAttribute('aria-pressed')).toBe('true');
  expect(scrolled).toHaveBeenCalledExactlyOnceWith(
    container.querySelector('.settings-group[data-group="Data on this machine"]'),
  );
});
