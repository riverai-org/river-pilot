// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import { DaemonCapabilities } from '../src/hooks';
import { modelName } from '../src/models';
import { Palette } from '../src/Palette';
import { Settings } from '../src/Settings';
import { defaultConfig } from '../src/types';
import { paneStart } from '../src/workspacePane';
import type { Updates } from '../src/UpdateControls';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
// This desktop has both vendor sign-ins' commands; no host answers here.
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string) => {
    if (command === 'vendor_sign_ins') return ['openai', 'anthropic'];
    throw new Error(`no host for ${command}`);
  }),
}));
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
const fail = vi.fn();
const close = vi.fn();
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

async function renderSettings(config: typeof defaultConfig) {
  await act(async () =>
    root.render(
      <Settings
        config={config}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={close}
        fail={fail}
      />,
    ),
  );
}

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  vi.mocked(backend).mockResolvedValue({ models: [], errors: [], sounds: [] });
  vi.mocked(action).mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await renderSettings({ ...defaultConfig, keys: { new_thread: 'mod+n', cycle_context: "mod+'" } });
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function button(text: string) {
  return [...container.querySelectorAll('button')].find((button) => button.textContent === text)!;
}

function input(label: string) {
  return [...container.querySelectorAll('label')]
    .find((labelElement) => labelElement.textContent?.includes(label))!
    .querySelector('input')!;
}

/** Turns to the page `label` names in the sidebar. */
async function go(label: string) {
  const page = [...container.querySelectorAll('.settings-nav button')].find(
    (button) => button.textContent === label,
  ) as HTMLButtonElement;
  await act(async () => page.click());
}

async function type(input: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function press(input: HTMLInputElement, key: string, modifiers: KeyboardEventInit = {}) {
  await act(async () => {
    input.dispatchEvent(
      new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...modifiers }),
    );
  });
}

async function record(input: HTMLInputElement, key: string) {
  await act(async () => input.focus());
  await press(input, key, { metaKey: true });
}

it('saves chat and editor font sizes independently', async () => {
  await go('Appearance');
  expect(input('Editor font size').value).toBe('11');
  expect(input('Chat text size').value).toBe('14');
  await type(input('Chat text size'), '18.5');
  await act(async () => button('Done').click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { chat: { fontSize: 18.5 } },
  });
  expect(input('Editor font size').value).toBe('11');
  vi.mocked(action).mockClear();
  await type(input('Editor font size'), '12.5');
  await act(async () => button('Done').click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { editor: { fontSize: 12.5 } },
  });
});

it('persists chat text direction (ltr, auto, rtl) and hides the control on older daemons', async () => {
  let save!: () => void;
  vi.mocked(action).mockReturnValue(
    new Promise<void>((resolve) => {
      save = resolve;
    }),
  );
  await renderSettings(defaultConfig);
  await go('Appearance');
  const select = [...container.querySelectorAll('label')]
    .find((label) => label.textContent?.includes('Chat text direction'))!
    .querySelector('select')!;
  expect(select.value).toBe('ltr');
  expect(Array.from(select.options).map((option) => option.value)).toEqual(['ltr', 'auto', 'rtl']);
  await act(async () => {
    select.value = 'auto';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { chatDirection: { mode: 'auto' } },
  });
  await expect.poll(() => select.value).toBe('auto');
  await act(async () => save());
  await renderSettings({ ...defaultConfig, chatDirection: { mode: 'rtl' } });
  const saved = [...container.querySelectorAll('label')]
    .find((label) => label.textContent?.includes('Chat text direction'))!
    .querySelector('select')!;
  expect(saved.value).toBe('rtl');

  await renderSettings({ ...defaultConfig, chatDirection: undefined });
  await go('Appearance');
  expect(
    [...container.querySelectorAll('label')].find((label) =>
      label.textContent?.includes('Chat text direction'),
    ),
  ).toBeUndefined();
});

it('keeps the latest report over the message box as a choice of this device, not of the host', async () => {
  await go('Appearance');
  const toggle = input('Keep the latest report over the message box');
  expect(toggle.checked).toBe(false);
  await act(async () => toggle.click());
  expect(input('Keep the latest report over the message box').checked).toBe(true);
  expect(localStorage.getItem('river-pilot-decision-placement')).toBe('composer');
  expect(action).not.toHaveBeenCalled();
  localStorage.removeItem('river-pilot-decision-placement');
});

it('toggles next-message previews on this desktop without editing the host configuration', async () => {
  await go('Agent');
  const toggle = input('Enable Tab completion');
  expect(toggle.closest('section')?.dataset.group).toBe('Model');
  // A host from before the model picker still supports its file-configured model.
  expect(container.querySelector('[data-search="nextMessage.model"]')).toBeNull();
  expect(toggle.checked).toBe(true);
  await act(async () => toggle.click());
  expect(toggle.checked).toBe(false);
  expect(localStorage.getItem('river-pilot-suggest-next-message')).toBe('off');
  await act(async () => toggle.click());
  expect(toggle.checked).toBe(true);
  expect(localStorage.getItem('river-pilot-suggest-next-message')).toBe('on');
  expect(action).not.toHaveBeenCalled();
});

it('asks the thread host again when Settings has a newly listed model', async () => {
  const config = {
    ...defaultConfig,
    providers: [{ ...defaultConfig.providers[0], baseUrl: 'https://discovery.test/v1' }],
  };
  const model = (id: string) => ({
    id: `hosted/${id}`,
    model: id,
    api: 'messages',
    provider: 'hosted',
  });
  const old = model('claude-sonnet-5-5');
  const added = model('claude-sonnet-5-6');
  const local = model('desktop-only');
  const open = () =>
    act(async () =>
      root.render(
        <DaemonCapabilities value={['host_models']}>
          <Palette
            config={config}
            host="discovery-host"
            current={old.id}
            currentEffort="high"
            currentWindow={null}
            recent={[]}
            choose={vi.fn()}
            close={close}
          />
        </DaemonCapabilities>,
      ),
    );
  Element.prototype.scrollIntoView = vi.fn();
  const now = Date.now();
  const clock = vi.spyOn(Date, 'now').mockReturnValue(now);
  vi.mocked(backend).mockResolvedValue({ models: [old], errors: [] });
  await open();
  expect(container.textContent).toContain(modelName(old.model));
  expect(container.textContent).not.toContain(modelName(added.model));
  clock.mockReturnValue(now + 60_000);
  vi.mocked(backend).mockResolvedValue({ models: [old, added, local], errors: [], sounds: [] });
  await renderSettings(config);
  await go('Agent');
  const options = container.querySelectorAll<HTMLOptionElement>(
    'select[data-search="defaultModel"] option',
  );
  expect([...options].map((option) => option.value)).toContain(added.id);
  vi.mocked(backend).mockResolvedValue({ models: [old, added], errors: [] });
  await open();
  await type(container.querySelector('input')!, 'sonnet');
  expect(container.textContent).toContain(modelName(added.model));
  expect(backend).toHaveBeenLastCalledWith('models', { host: 'discovery-host' });
  await type(container.querySelector('input')!, '');
  expect(container.textContent).not.toContain(local.model);
});

it('distinguishes the same model on two providers and saves the chosen route', async () => {
  const hosted = 'hosted-interactions/shared';
  const gateway = {
    id: 'gateway/shared',
    model: 'shared',
    providerName: 'Gateway',
    api: 'interactions',
  };
  vi.mocked(backend).mockResolvedValue({
    models: [
      gateway,
      { id: hosted, model: 'shared', group: 'hosted', groupName: 'Hosted', api: 'interactions' },
    ],
    errors: [],
  });
  const renderDefault = async (defaultModel: string, baseUrl: string) => {
    await renderSettings({
      ...defaultConfig,
      providers: [{ ...defaultConfig.providers[0], baseUrl }],
      defaultModel,
    });
    return container.querySelector<HTMLSelectElement>('select[data-search="defaultModel"]')!;
  };
  await go('Agent');
  const picker = await renderDefault(gateway.id, 'https://defaults.test/v1');
  expect(picker.selectedOptions[0].text).toBe('shared · Gateway');
  expect([...picker.options].map((option) => option.text).sort()).toEqual([
    'shared · Gateway',
    'shared · Hosted',
  ]);
  await act(async () => {
    picker.value = [...picker.options].find((option) => option.text === 'shared · Hosted')!.value;
    picker.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { defaultModel: hosted },
  });
  // A saved model stays selected even if its provider stops listing it.
  vi.mocked(backend).mockResolvedValue({ models: [gateway], errors: [] });
  const refreshed = await renderDefault(hosted, 'https://unlisted.test/v1');
  expect(refreshed.value).toBe(hosted);
  expect(refreshed.selectedOptions[0].text).toBe(hosted);
  expect([...refreshed.options].map((option) => option.value)).toContain(gateway.id);
});

it('keeps the configured completion model and offers only choices the host supports', async () => {
  vi.mocked(backend).mockResolvedValue({
    models: [
      { id: 'openai/gpt-6-luna', api: 'responses', nextMessage: true },
      { id: 'openai/gpt-5.4-mini', api: 'responses', nextMessage: true },
      { id: 'openai/gpt-6-astra', api: 'responses' },
    ],
    errors: [],
    sounds: [],
  });
  const config = {
    ...defaultConfig,
    // Another endpoint is another catalog, listed afresh from the mock above.
    providers: [{ ...defaultConfig.providers[0], baseUrl: 'https://completion.test/v1' }],
    nextMessage: { model: 'openai/gpt-5.6-luna' },
  };
  await renderSettings(config);
  await go('Agent');
  const picker = container.querySelector<HTMLSelectElement>(
    'select[data-search="nextMessage.model"]',
  )!;
  expect(container.querySelector('[data-search="nextMessage.geminiModel"]')).toBeNull();
  expect(picker.closest('section')).toBe(input('Enable Tab completion').closest('section'));
  expect(picker.value).toBe('openai/gpt-5.6-luna');
  // What the help says goes out is what does: excerpts and flags, never plan or
  // question text, but a built plan's title.
  const help = container.querySelector('#tab-completion-model-help')!.textContent!;
  expect(help).toContain('excerpts of');
  expect(help).toContain('never their text');
  expect(help).toContain('named by its title');
  expect(help).not.toContain('waiting question');
  expect([...picker.options].map(({ value }) => value).sort()).toEqual([
    '',
    'openai/gpt-5.4-mini',
    'openai/gpt-5.6-luna',
    'openai/gpt-6-luna',
  ]);
  await act(async () => {
    picker.value = 'openai/gpt-6-luna';
    picker.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { nextMessage: { model: 'openai/gpt-6-luna' } },
  });
  expect(input('Enable Tab completion').checked).toBe(true);
});

it('offers all fast completion models in one picker across providers', async () => {
  vi.mocked(backend).mockResolvedValue({
    models: [
      { id: 'openai/gpt-6-luna', api: 'responses', nextMessage: true },
      { id: 'google/gemini-4-hydrogen', api: 'interactions', nextMessage: true },
      { id: 'anthropic/claude-haiku-4-5', api: 'messages', nextMessage: true },
      { id: 'relay/deepseek-ai/DeepSeek-V4.1-Flash-1017', api: 'responses', nextMessage: true },
      { id: 'google/gemini-4-carbon', api: 'interactions' },
      { id: 'anthropic/claude-opus-4-6', api: 'messages' },
    ],
    errors: [],
    sounds: [],
  });
  await renderSettings({
    ...defaultConfig,
    providers: [{ ...defaultConfig.providers[0], baseUrl: 'https://completion-all.test/v1' }],
    nextMessage: { model: 'google/gemini-3.8-flash' },
  });
  await go('Agent');
  const picker = container.querySelector<HTMLSelectElement>('[data-search="nextMessage.model"]')!;
  expect(container.querySelector('[data-search="nextMessage.geminiModel"]')).toBeNull();
  expect(picker.value).toBe('google/gemini-3.8-flash');
  expect([...picker.options].map((option) => option.value)).toEqual([
    '',
    'anthropic/claude-haiku-4-5',
    'google/gemini-3.8-flash',
    'google/gemini-4-hydrogen',
    'openai/gpt-6-luna',
    'relay/deepseek-ai/DeepSeek-V4.1-Flash-1017',
  ]);
  await act(async () => {
    picker.value = 'google/gemini-4-hydrogen';
    picker.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { nextMessage: { model: 'google/gemini-4-hydrogen' } },
  });
});

it('chooses how the workspace pane opens, saved on the device and followed from the tab strip', async () => {
  await go('Appearance');
  const starts = () =>
    [...container.querySelectorAll('[aria-label="Files and views open as"] [role="radio"]')].map(
      (tile) => tile.getAttribute('aria-checked') === 'true',
    );
  expect(starts()).toEqual([true, false]);
  await act(async () =>
    container
      .querySelectorAll<HTMLButtonElement>(
        '[aria-label="Files and views open as"] [role="radio"]',
      )[1]
      .click(),
  );
  expect(starts()).toEqual([false, true]);
  expect(localStorage.getItem('river-pilot-pane-start')).toBe('beside');
  expect(sessionStorage.getItem('river-pilot-pane-placement')).toBeNull();
  // The tab strip's button sets the same choice, and the tiles follow it.
  await act(async () => paneStart.set('takeover'));
  expect(starts()).toEqual([true, false]);
  expect(localStorage.getItem('river-pilot-pane-start')).toBe('takeover');
});

it('saves full-width chat tables and hides the toggle for a host that cannot store it', async () => {
  await go('Appearance');
  const tile = (name: string) =>
    [
      ...container.querySelectorAll<HTMLButtonElement>(
        '[aria-label="Tables in a reply"] [role="radio"]',
      ),
    ].find((tile) => tile.textContent === name);
  expect(tile('Full width')!.getAttribute('aria-checked')).toBe('true');
  await act(async () => tile('Text column')!.click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { chatTables: { fullWidth: false } },
  });
  await act(async () =>
    root.render(
      <Settings
        config={{ ...defaultConfig, chatTables: undefined }}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={close}
        fail={fail}
      />,
    ),
  );
  expect(tile('Full width')).toBeUndefined();
  expect(input('Chat text size').value).toBe('14');
});

it('saves the title bar’s warp name, on by default, and hides the toggle for a host that cannot store it', async () => {
  await go('Appearance');
  const toggle = () =>
    [...container.querySelectorAll('label')]
      .find((label) => label.textContent === 'Show the warp in the title bar')
      ?.querySelector('input');
  expect(toggle()!.checked).toBe(true);
  await act(async () => toggle()!.click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { titleBar: { warpName: false } },
  });
  await act(async () =>
    root.render(
      <Settings
        config={{ ...defaultConfig, titleBar: undefined }}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={close}
        fail={fail}
      />,
    ),
  );
  expect(toggle()).toBeUndefined();
});

it('saves sidebar idle folding, on by default, and hides the toggle for a host that cannot store it', async () => {
  await go('Appearance');
  const toggle = () =>
    [...container.querySelectorAll('label')]
      .find((label) => label.textContent === 'Fold idle threads in the thread list')
      ?.querySelector('input');
  expect(toggle()!.checked).toBe(true);
  await act(async () => toggle()!.click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { sidebar: { foldIdle: false } },
  });
  await act(async () =>
    root.render(
      <Settings
        config={{ ...defaultConfig, sidebar: undefined }}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={close}
        fail={fail}
      />,
    ),
  );
  expect(toggle()).toBeUndefined();
});

it('saves the sidebar’s Needs you tab, off by default, and hides the toggle for a host that cannot store it', async () => {
  await go('Appearance');
  const toggle = () =>
    [...container.querySelectorAll('label')]
      .find((label) => label.textContent === 'Show the Needs you tab in the sidebar')
      ?.querySelector('input');
  expect(toggle()!.checked).toBe(false);
  await act(async () => toggle()!.click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { sidebarTabs: { needsYou: true } },
  });
  await act(async () =>
    root.render(
      <Settings
        config={{ ...defaultConfig, sidebarTabs: undefined }}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={close}
        fail={fail}
      />,
    ),
  );
  expect(toggle()).toBeUndefined();
});

it('does not offer unsupported chat patches to an older daemon', async () => {
  await act(async () =>
    root.render(
      <Settings
        config={{ ...defaultConfig, chat: undefined }}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={close}
        fail={fail}
      />,
    ),
  );
  await go('Appearance');
  expect(container.querySelector('[aria-label="Chat base font size"]')).toBeNull();
  await type(input('Editor font size'), '12');
  await act(async () => button('Done').click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { editor: { fontSize: 12 } },
  });
});

it('records pressed keys and saves without requiring blur', async () => {
  await act(async () => button('Keyboard').click());
  expect(input('New thread').value).toBe('⌘N');
  expect(input('Cycle context length').value).toBe("⌘'");
  expect(input('Cycle context length').readOnly).toBe(true);
  expect(action).not.toHaveBeenCalled();
  await record(input('Cycle context length'), 'k');
  expect(input('Cycle context length').value).toBe('⌘K');
  await act(async () => button('Done').click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { keys: { cycle_context: 'cmd+k' } },
  });
  expect(container.querySelector('.settings-footer [role="status"]')?.textContent).toBe('Saved');
});

it('waits for a full chord and consumes shortcuts and Escape without closing Settings', async () => {
  await act(async () => button('Keyboard').click());
  const shortcut = input('New thread');
  const globalKey = vi.fn();
  window.addEventListener('keydown', globalKey);
  try {
    await act(async () => shortcut.focus());
    await press(shortcut, 'Meta', { metaKey: true });
    expect(shortcut.value).toBe('Press shortcut…');
    await press(shortcut, 'Escape');
    expect(shortcut.value).toBe('⌘N');
    expect(close).not.toHaveBeenCalled();
    expect(action).not.toHaveBeenCalled();
    await record(shortcut, 'n');
    expect(shortcut.value).toBe('⌘N');
    expect(globalKey).not.toHaveBeenCalled();
  } finally {
    window.removeEventListener('keydown', globalKey);
  }
});

it.each(['k', 'Backspace', 'Delete'])(
  'discards %s on Escape before blur can save it',
  async (key) => {
    await act(async () => button('Keyboard').click());
    const shortcut = input('New thread');
    await act(async () => shortcut.focus());
    await press(shortcut, key, { metaKey: key === 'k' });
    expect(shortcut.value).toBe(key === 'k' ? '⌘K' : 'Not set');
    await press(shortcut, 'Escape');
    expect(shortcut.value).toBe('⌘N');
    expect(document.activeElement).not.toBe(shortcut);
    expect(close).not.toHaveBeenCalled();
    expect(action).not.toHaveBeenCalled();
    expect(container.querySelector('.settings-footer [role="status"]')?.textContent).toBe('');
    await act(async () => button('Done').click());
    expect(action).not.toHaveBeenCalled();
  },
);

it('keeps other staged settings when cancelling a shortcut', async () => {
  await go('Appearance');
  await type(input('Editor font size'), '14');
  await act(async () => button('Keyboard').click());
  const shortcut = input('New thread');
  await record(shortcut, 'k');
  await press(shortcut, 'Escape');
  expect(container.querySelector('.settings-footer [role="status"]')?.textContent).toBe(
    'Unsaved changes',
  );
  await act(async () => button('Done').click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { editor: { fontSize: 14 } },
  });
});

it('accepts a replacement chord without requiring another click', async () => {
  await act(async () => button('Keyboard').click());
  const shortcut = input('New thread');
  await record(shortcut, 'k');
  await press(shortcut, 't', { metaKey: true });
  expect(shortcut.value).toBe('⌘T');
  await act(async () => button('Done').click());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { keys: { new_thread: 'cmd+t' } },
  });
});

it('clears a shortcut and autosaves on blur', async () => {
  await act(async () => button('Keyboard').click());
  const shortcut = input('New thread');
  await act(async () => shortcut.focus());
  await press(shortcut, 'Backspace');
  expect(shortcut.value).toBe('Not set');
  await act(async () => shortcut.blur());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { keys: { new_thread: '' } },
  });
});

it.each([false, true])('keeps Tab navigation with shift=%s', async (shiftKey) => {
  await act(async () => button('Keyboard').click());
  const shortcut = input('New thread');
  await act(async () => shortcut.focus());
  const event = new KeyboardEvent('keydown', {
    key: 'Tab',
    shiftKey,
    bubbles: true,
    cancelable: true,
  });
  await act(async () => shortcut.dispatchEvent(event));
  expect(event.defaultPrevented).toBe(false);
  await act(async () => shortcut.blur());
  expect(shortcut.value).toBe('⌘N');
  expect(action).not.toHaveBeenCalled();
});

it('waits for autosave without claiming success or submitting twice', async () => {
  await go('Appearance');
  let complete!: () => void;
  vi.mocked(action).mockReturnValueOnce(new Promise<void>((resolve) => (complete = resolve)));
  const font = input('Editor font size');
  await type(font, '14');
  await act(async () => font.dispatchEvent(new FocusEvent('focusout', { bubbles: true })));
  await act(async () => button('Done').click());
  expect(button('Saving…').disabled).toBe(true);
  expect(action).toHaveBeenCalledTimes(1);
  expect(close).not.toHaveBeenCalled();
  await act(async () => complete());
  expect(button('Done').disabled).toBe(false);
  expect(container.querySelector('.settings-footer [role="status"]')?.textContent).toBe('Saved');
  expect(close).toHaveBeenCalledOnce();
});

it('keeps failed edits for an explicit Save retry', async () => {
  vi.mocked(action).mockRejectedValueOnce(new Error('Disk is read-only'));
  await act(async () => button('Keyboard').click());
  const shortcut = input('New thread');
  await record(shortcut, 't');
  await act(async () => button('Done').click());
  expect(fail).toHaveBeenCalledOnce();
  expect(shortcut.value).toBe('⌘T');
  await act(async () => button('General').click());
  await act(async () => button('Keyboard').click());
  expect(input('New thread').value).toBe('⌘T');
  expect(container.querySelector('.settings-footer [role="status"]')?.textContent).toContain(
    'Couldn’t save',
  );
  // Settings stays open to say what failed, and closes once the retry is stored.
  expect(close).not.toHaveBeenCalled();
  await act(async () => button('Done').click());
  expect(action).toHaveBeenCalledTimes(2);
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { keys: { new_thread: 'cmd+t' } },
  });
  expect(container.querySelector('.settings-footer [role="status"]')?.textContent).toBe('Saved');
  expect(close).toHaveBeenCalledOnce();
});

it('keeps rejected checkbox edits visible and retries the displayed value', async () => {
  vi.mocked(action).mockRejectedValueOnce(new Error('Disk is read-only'));
  await act(async () => input('When an agent finishes').click());
  expect(input('When an agent finishes').checked).toBe(false);
  await act(async () => button('Keyboard').click());
  await act(async () => button('General').click());
  expect(input('When an agent finishes').checked).toBe(false);
  await act(async () => button('Done').click());
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { notifications: { onIdle: false } },
  });
});

it('keeps rejected select edits visible and retries the displayed value', async () => {
  await go('Agent');
  vi.mocked(action).mockRejectedValueOnce(new Error('Disk is read-only'));
  const effort = () =>
    [...container.querySelectorAll('label')]
      .find((label) => label.querySelector('span')?.textContent === 'Reasoning effort')!
      .querySelector('select')!;
  await act(async () => {
    effort().value = 'low';
    effort().dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(effort().value).toBe('low');
  await act(async () => button('Keyboard').click());
  await go('Agent');
  expect(effort().value).toBe('low');
  await act(async () => button('Done').click());
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { defaultEffort: 'low' },
  });
});

it('shows invalid staged values after navigation and saves the visible correction', async () => {
  await go('Appearance');
  vi.mocked(action).mockRejectedValueOnce(new Error('Font size must be between 8 and 32'));
  await type(input('Editor font size'), '7');
  await act(async () => button('Done').click());
  await act(async () => button('Keyboard').click());
  await go('Appearance');
  expect(input('Editor font size').value).toBe('7');
  await type(input('Editor font size'), '14');
  await act(async () => button('Done').click());
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { editor: { fontSize: 14 } },
  });
});

it('does not discard a newer edit when an earlier autosave completes', async () => {
  await go('Appearance');
  let complete!: () => void;
  vi.mocked(action).mockReturnValueOnce(new Promise<void>((resolve) => (complete = resolve)));
  const font = input('Editor font size');
  await type(font, '14');
  await act(async () => font.dispatchEvent(new FocusEvent('focusout', { bubbles: true })));
  await type(font, '15');
  await act(async () => complete());
  await act(async () => button('Done').click());
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { editor: { fontSize: 15 } },
  });
});

it('saves the reviewer model and effort, offered only once the host says it stores the effort', async () => {
  await go('Agent');
  const select = (text: string) =>
    [...container.querySelectorAll('label')]
      .find((label) => label.querySelector('span')?.textContent === text)
      ?.querySelector('select');
  const choose = async (text: string, value: string) =>
    act(async () => {
      select(text)!.value = value;
      select(text)!.dispatchEvent(new Event('change', { bubbles: true }));
    });
  const render = (config: typeof defaultConfig) =>
    act(async () =>
      root.render(
        <Settings
          config={config}
          configPath="/fixture/config.toml"
          updates={updates}
          chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
          section="general"
          close={close}
          fail={fail}
        />,
      ),
    );
  vi.mocked(backend).mockResolvedValue({
    models: [
      { id: 'claude-fable-5-2', api: 'messages' },
      { id: 'gpt-6-astra', api: 'responses' },
      { id: 'gpt-6.2-astra', api: 'responses' },
      {
        id: 'moonshotai/Kimi-K3.1-Pro',
        api: 'responses',
        efforts: ['low', 'high', 'max'],
      },
      {
        id: 'nvidia/NVIDIA-Nemotron-3.5-Super-VL-120B-A12B-NVFP4',
        api: 'responses',
        efforts: ['medium', 'high'],
      },
    ],
    errors: [],
    sounds: [],
  });
  // Another endpoint is another catalog, listed afresh from the mock above.
  const listing = {
    ...defaultConfig,
    providers: [{ ...defaultConfig.providers[0], baseUrl: 'https://x/v1' }],
  };
  // The startup config, before the host answers: no effort to set.
  await render(listing);
  expect(select('Reviewer model')!.value).toBe('gpt-6-astra');
  expect(select('Reviewer reasoning effort')).toBeUndefined();
  await render({ ...listing, reviewEffort: { effort: 'xhigh' } });
  expect(select('Reviewer reasoning effort')!.value).toBe('xhigh');
  await choose('Reviewer model', 'moonshotai/Kimi-K3.1-Pro');
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { review: { model: 'moonshotai/Kimi-K3.1-Pro' } },
  });
  // The host's answer: the saved reviewer. Kimi has no xhigh, so it shows
  // the high a spawn falls back to.
  await render({
    ...listing,
    review: { model: 'moonshotai/Kimi-K3.1-Pro' },
    reviewEffort: { effort: 'xhigh' },
  });
  const efforts = [...select('Reviewer reasoning effort')!.options].map((option) => option.value);
  expect(efforts).toEqual(['', 'low', 'high', 'max']);
  expect(select('Reviewer reasoning effort')!.value).toBe('high');
  await choose('Reviewer reasoning effort', '');
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { reviewEffort: { effort: '' } },
  });
  // A provider that serves Nemotron at medium or high lists those.
  await render({
    ...listing,
    review: { model: 'nvidia/NVIDIA-Nemotron-3.5-Super-VL-120B-A12B-NVFP4' },
    reviewEffort: { effort: 'medium' },
  });
  expect([...select('Reviewer reasoning effort')!.options].map((option) => option.value)).toEqual([
    '',
    'medium',
    'high',
  ]);
  expect(select('Reviewer reasoning effort')!.value).toBe('medium');
  // A nickname the host resolves: the saved level shows as it is.
  await render({
    ...listing,
    review: { model: 'K3.1-Pro' },
    reviewEffort: { effort: 'max' },
  });
  expect(select('Reviewer model')!.value).toBe('K3.1-Pro');
  expect(select('Reviewer reasoning effort')!.value).toBe('max');
});

it('saves the send-after-turn key and hides it for a host that cannot store it', async () => {
  await go('Agent');
  const toggle = () =>
    [...container.querySelectorAll('label')]
      .find((label) => label.textContent?.includes('Tab queues a message until the turn ends'))
      ?.querySelector('input');
  expect(toggle()!.checked).toBe(false);
  await act(async () => toggle()!.click());
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { sendAfterTurn: { enabled: true } },
  });
  await act(async () => {
    root.render(
      <Settings
        config={{ ...defaultConfig, sendAfterTurn: undefined }}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={close}
        fail={fail}
      />,
    );
  });
  expect(toggle()).toBeUndefined();
});

it('saves the web search mode to its own patch and hides the key in None mode', async () => {
  await go('Agent');
  const radio = (label: string) =>
    [...container.querySelectorAll<HTMLInputElement>('input[type="radio"]')].find((input) =>
      input.parentElement?.textContent?.includes(label),
    )!;
  expect(radio('Provider-hosted').checked, 'provider-hosted is the default').toBe(true);
  expect(container.textContent).not.toContain('OpenAI search context');
  await act(async () => radio('Serper').click());
  expect(action).toHaveBeenCalledWith({
    action: 'set_config',
    patch: { webSearchMode: { mode: 'serper' } },
  });
  const render = async (mode: 'hosted' | 'none') =>
    act(async () =>
      root.render(
        <Settings
          config={{
            ...defaultConfig,
            webSearchMode: { ...defaultConfig.webSearchMode!, mode },
          }}
          configPath="/fixture/config.toml"
          updates={updates}
          chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
          section="general"
          close={close}
          fail={fail}
        />,
      ),
    );
  // The host saves the mode and sends the new config back.
  await render('hosted');
  expect(radio('Provider-hosted').checked).toBe(true);
  expect(container.textContent).toContain('Other models use Serper');
  expect(container.querySelector('section[aria-label="Web search"]')).not.toBeNull();
  await render('none');
  expect(container.querySelector('section[aria-label="Web search"]')).toBeNull();
});

it('shows no search mode to an older daemon', async () => {
  await act(async () =>
    root.render(
      <Settings
        config={{ ...defaultConfig, webSearchMode: undefined }}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={close}
        fail={fail}
      />,
    ),
  );
  await go('Agent');
  expect(container.querySelector('[aria-label="Search mode"]')).toBeNull();
});

it('offers the memory agent switch only to a daemon that honours it, and saves it', async () => {
  await go('Agent');
  const toggle = () =>
    [...container.querySelectorAll('label')]
      .find((label) => label.textContent?.includes('Let the memory agent change memories'))
      ?.querySelector('input');
  // A daemon from before the switch would store it and do nothing.
  expect(toggle()).toBeUndefined();
  await act(async () => {
    root.render(
      <DaemonCapabilities value={['memory', 'memory_autonomy']}>
        <Settings
          config={defaultConfig}
          configPath="/fixture/config.toml"
          updates={updates}
          chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
          section={{ page: 'agent' }}
          close={close}
          fail={fail}
        />
      </DaemonCapabilities>,
    );
  });
  expect(toggle()!.checked).toBe(false);
  await act(async () => toggle()!.click());
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { memoryAgent: { autonomous: true } },
  });
});

it('offers learning from conversations only to a daemon whose dreams do it, and saves it', async () => {
  await go('Agent');
  const toggle = () =>
    [...container.querySelectorAll('label')]
      .find((label) => label.textContent?.includes('Learn new memories from conversations'))
      ?.querySelector('input');
  const show = (capabilities: string[]) =>
    act(async () => {
      root.render(
        <DaemonCapabilities value={capabilities}>
          <Settings
            config={defaultConfig}
            configPath="/fixture/config.toml"
            updates={updates}
            chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
            section={{ page: 'agent' }}
            close={close}
            fail={fail}
          />
        </DaemonCapabilities>,
      );
    });
  // A daemon from before dream analyses would store it and learn nothing.
  await show(['memory', 'memory_autonomy']);
  expect(toggle()).toBeUndefined();
  await show(['memory', 'memory_learning']);
  expect(toggle()!.checked).toBe(false);
  await act(async () => toggle()!.click());
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { memory: { inference: { enabled: true } } },
  });
});

it.each([
  [
    'the close button',
    async () => {
      button('×').click();
    },
  ],
  [
    'Escape',
    async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
    },
  ],
  ['a click outside', async () => container.querySelector<HTMLElement>('.modal-backdrop')!.click()],
])('loses no edit still being typed when closed by %s', async (_, leave) => {
  await go('Appearance');
  const font = input('Editor font size');
  await act(async () => font.focus());
  await type(font, '13');
  // Not yet left, so not yet saved.
  expect(action).not.toHaveBeenCalled();
  await act(leave);
  expect(close).toHaveBeenCalledOnce();
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { editor: { fontSize: 13 } },
  });
});

it('applies every kind of setting as it changes, a field once left or on Enter', async () => {
  // A checkbox and a menu save at once.
  await act(async () => input('When an agent finishes').click());
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { notifications: { onIdle: false } },
  });
  // A text field saves on Enter, a number field when left.
  const prefix = container.querySelector<HTMLInputElement>(
    '[data-search="worktrees.branchPrefix"]',
  )!;
  await act(async () => prefix.focus());
  await type(prefix, 'me/');
  await press(prefix, 'Enter');
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { worktrees: { branchPrefix: 'me/' } },
  });
  await go('Appearance');
  const size = input('Chat text size');
  await type(size, '16');
  await act(async () => size.dispatchEvent(new FocusEvent('focusout', { bubbles: true })));
  expect(action).toHaveBeenLastCalledWith({
    action: 'set_config',
    patch: { chat: { fontSize: 16 } },
  });
  // Nothing was left to save: Done just closes.
  vi.mocked(action).mockClear();
  await act(async () => button('Done').click());
  expect(action).not.toHaveBeenCalled();
  expect(close).toHaveBeenCalledOnce();
});

// Hosts and Phones are mocked away here; the palette's test finds them by their old names.
it('finds a pane’s settings by the names they had before', async () => {
  const search = async (query: string) => {
    const box = container.querySelector<HTMLInputElement>('input[aria-label="Search settings"]')!;
    await type(box, query);
  };
  const headings = () =>
    [...container.querySelectorAll('.settings-heading')]
      .filter((heading) => !heading.closest('[data-search-hidden]'))
      .map((heading) => heading.textContent);
  for (const [query, heading] of [
    ['providers', 'Providers'],
    ['web search', 'Agent›Web search'],
  ]) {
    await search(query);
    expect(headings(), query).toContain(heading);
  }
});

it('opens where older links point: Providers, Hosts, and a page by its id', async () => {
  const opened = (section: Parameters<typeof Settings>[0]['section']) =>
    act(async () => {
      root.unmount();
      root = createRoot(container);
      root.render(
        <Settings
          config={defaultConfig}
          configPath="/fixture/config.toml"
          updates={updates}
          chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
          section={section}
          close={close}
          fail={fail}
        />,
      );
    });
  const pressed = () =>
    container.querySelector('.settings-nav button[aria-pressed="true"]')?.textContent;
  Element.prototype.scrollIntoView = vi.fn();
  await opened('endpoints');
  expect(pressed()).toBe('Providers');
  await opened('hosts');
  expect(pressed()).toBe('Hosts');
  expect(Element.prototype.scrollIntoView).toHaveBeenCalled();
  await opened('phones');
  expect(pressed()).toBe('Phones');
  await opened('connections');
  expect(pressed()).toBe('Hosts');
  await opened({ page: 'connections' });
  expect(pressed()).toBe('Hosts');
  await opened({ page: 'connections', group: 'Hosts' });
  expect(pressed()).toBe('Hosts');
  await opened({ page: 'connections', group: 'Phones' });
  expect(pressed()).toBe('Phones');
  await opened({ page: 'agent', group: 'Memory' });
  expect(pressed()).toBe('Agent');
});

it('shows what only a Mac has only on a Mac', async () => {
  const label = 'Use the area around the camera in full screen';
  await go('Appearance');
  const platform = vi.spyOn(navigator, 'platform', 'get');
  platform.mockReturnValue('Linux x86_64');
  await go('General');
  await go('Appearance');
  expect(container.textContent).not.toContain(label);
  expect(container.textContent).not.toContain('Dynamic Island skin');
  platform.mockReturnValue('MacIntel');
  await go('General');
  await go('Appearance');
  expect(container.textContent).toContain(label);
});

it('keeps the build and updates in About, and marks About while an update waits', async () => {
  await go('About');
  expect(container.querySelector('.settings-side .build-id')).toBeNull();
  expect(button('Check for updates')).toBeDefined();
  await act(async () =>
    root.render(
      <Settings
        config={defaultConfig}
        configPath="/fixture/config.toml"
        updates={{
          ...updates,
          status: { available: true, currentBuildId: 'b1' } as unknown as Updates['status'],
        }}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={close}
        fail={fail}
      />,
    ),
  );
  expect(container.querySelector('.settings-nav [aria-label="Update available"]')).not.toBeNull();
  expect(button('Update available')).toBeDefined();
});

it('sends a field’s save once when it is left by closing, while the save is under way', async () => {
  await go('Appearance');
  let answer!: () => void;
  vi.mocked(action).mockReturnValueOnce(new Promise<void>((resolve) => (answer = resolve)));
  const font = input('Editor font size');
  await act(async () => font.focus());
  await type(font, '13');
  // A pointer on × leaves the field first, which saves it.
  await act(async () => font.blur());
  await act(async () => button('×').click());
  await act(async () => answer());
  expect(action).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { editor: { fontSize: 13 } },
  });
  expect(close).toHaveBeenCalledOnce();
});
