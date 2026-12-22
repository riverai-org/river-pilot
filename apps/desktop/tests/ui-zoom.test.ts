// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { attachUiZoom } from '../src/uiZoom';
import { resolve, runAction } from '../src/keys';
import { defaultConfig, type Config } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: vi.fn(() => ({ setZoom: vi.fn().mockResolvedValue(undefined) })),
}));
const setZoom = vi.fn<(scale: number) => Promise<void>>();
const fail = vi.fn();
let stop: (() => void) | undefined;
let config: Config;

beforeEach(() => {
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
  });
  vi.mocked(getCurrentWebview).mockReturnValue({ setZoom } as unknown as ReturnType<
    typeof getCurrentWebview
  >);
  setZoom.mockResolvedValue(undefined);
  config = defaultConfig;
  document.body.innerHTML = '<textarea></textarea><div contenteditable="true"></div>';
});
afterEach(() => {
  stop?.();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

function start() {
  stop = attachUiZoom((event) => resolve(config, event)?.action, fail);
}
function key(key: string, options: KeyboardEventInit = {}, target: Element = document.body) {
  const event = new KeyboardEvent('keydown', {
    key,
    metaKey: true,
    bubbles: true,
    cancelable: true,
    ...options,
  });
  target.dispatchEvent(event);
  return event.defaultPrevented;
}
async function saved(percent: number) {
  await vi.waitFor(() => {
    expect(localStorage.getItem('river-pilot-ui-zoom')).toBe(String(percent));
    expect(setZoom).toHaveBeenLastCalledWith(percent / 100);
    expect(document.documentElement.style.getPropertyValue('--ui-zoom')).toBe(
      String(percent / 100),
    );
  });
}

it('zooms the webview with equals, shifted plus, numpad plus, minus, and reset', async () => {
  start();
  await saved(100);
  expect(key('=')).toBe(true);
  await saved(110);
  expect(key('+', { shiftKey: true })).toBe(true);
  await saved(120);
  // macOS reports ⌘⇧= (⌘+) with the unshifted key.
  expect(key('=', { shiftKey: true, code: 'Equal' })).toBe(true);
  await saved(130);
  expect(key('+', { code: 'NumpadAdd' })).toBe(true);
  await saved(140);
  expect(key('-', { code: 'NumpadSubtract' })).toBe(true);
  await saved(130);
  expect(key('-')).toBe(true);
  await saved(120);
  expect(key('0')).toBe(true);
  await saved(100);
  expect(fail).not.toHaveBeenCalled();
});

it('works with Ctrl and while typing in textareas and rich editors', async () => {
  start();
  await saved(100);
  for (const target of document.querySelectorAll('textarea, [contenteditable]')) {
    expect(key('=', { metaKey: false, ctrlKey: true }, target)).toBe(true);
  }
  await saved(120);
});

it('leaves typing, unrelated modifiers, IME, and handled editor events alone', async () => {
  start();
  await saved(100);
  for (const options of [
    { metaKey: false },
    { altKey: true },
    { shiftKey: true, altKey: true },
    { isComposing: true },
    { keyCode: 229 },
  ]) {
    expect(key('=', options)).toBe(false);
  }
  const editor = document.querySelector('textarea')!;
  editor.addEventListener('keydown', (event) => event.preventDefault());
  key('=', {}, editor);
  await Promise.resolve();
  expect(setZoom).toHaveBeenCalledTimes(1);
});

it('restores the local zoom and clamps repeated shortcuts to 50–200%', async () => {
  localStorage.setItem('river-pilot-ui-zoom', '150');
  start();
  await saved(150);
  for (let i = 0; i < 30; i++) expect(key('=', { repeat: true })).toBe(true);
  await saved(200);
  for (let i = 0; i < 30; i++) expect(key('-', { repeat: true })).toBe(true);
  await saved(50);
  expect(key('0')).toBe(true);
  await saved(100);
});

it.each(['garbage', 'NaN', 'Infinity', '-10', '0', '49', '201', ''])(
  'resets an invalid saved zoom (%s) to 100%',
  async (value) => {
    localStorage.setItem('river-pilot-ui-zoom', value);
    start();
    await saved(100);
  },
);

it('uses defaults with an older host and follows remapped or disabled bindings live', async () => {
  config = { ...defaultConfig, keybindings: { bindings: { new_thread: ['mod+n'] }, errors: [] } };
  start();
  await saved(100);
  expect(key('=')).toBe(true);
  await saved(110);
  config = {
    ...config,
    keybindings: { bindings: { zoom_in: ['mod+j'], zoom_out: [] }, errors: [] },
  };
  expect(key('=')).toBe(false);
  expect(key('-')).toBe(false);
  expect(key('j')).toBe(true);
  await saved(120);
});

it('serializes rapid changes and only persists successful native updates', async () => {
  start();
  await saved(100);
  let release!: () => void;
  setZoom.mockImplementationOnce(
    () =>
      new Promise<void>((resolve) => {
        release = resolve;
      }),
  );
  key('=');
  key('=');
  key('-');
  await vi.waitFor(() => expect(setZoom).toHaveBeenCalledTimes(2));
  expect(localStorage.getItem('river-pilot-ui-zoom')).toBe('100');
  release();
  await vi.waitFor(() => expect(setZoom).toHaveBeenCalledTimes(4));
  await saved(110);
  expect(setZoom.mock.calls.map(([scale]) => scale)).toEqual([1, 1.1, 1.2, 1.1]);

  setZoom.mockRejectedValueOnce(new Error('native failure'));
  key('=');
  await vi.waitFor(() => expect(fail).toHaveBeenCalledOnce());
  expect(localStorage.getItem('river-pilot-ui-zoom')).toBe('110');
  expect(document.documentElement.style.getPropertyValue('--ui-zoom')).toBe('1.1');
  key('=');
  await saved(120);
});

it.each([false, true])(
  'preserves native button clearance during a pending zoom-in (failure: %s)',
  async (failure) => {
    localStorage.setItem('river-pilot-ui-zoom', '50');
    start();
    await saved(50);
    let complete!: () => void;
    setZoom.mockImplementationOnce(
      () =>
        new Promise<void>((resolve, reject) => {
          complete = () => (failure ? reject(new Error('native failure')) : resolve());
        }),
    );
    key('=');
    await vi.waitFor(() => expect(setZoom).toHaveBeenCalledTimes(2));
    expect(document.documentElement.style.getPropertyValue('--ui-zoom')).toBe('0.5');
    expect(localStorage.getItem('river-pilot-ui-zoom')).toBe('50');
    complete();
    if (failure) {
      await vi.waitFor(() => expect(fail).toHaveBeenCalledOnce());
      expect(document.documentElement.style.getPropertyValue('--ui-zoom')).toBe('0.5');
      expect(localStorage.getItem('river-pilot-ui-zoom')).toBe('50');
    } else {
      await saved(60);
    }
  },
);

it('does not let an older failure rewind a newer request for the same zoom', async () => {
  start();
  await saved(100);
  setZoom.mockRejectedValueOnce(new Error('older request failed'));
  key('=');
  key('=');
  key('-');
  await vi.waitFor(() => expect(setZoom).toHaveBeenCalledTimes(4));
  await saved(110);
  key('=');
  await saved(120);
});

it('removes the listener and cancels queued work on cleanup', async () => {
  start();
  await saved(100);
  key('=');
  stop!();
  expect(key('=')).toBe(false);
  await Promise.resolve();
  expect(setZoom).toHaveBeenCalledTimes(1);
});

/** The commands usage analytics were told ran, each with how. */
const commandsRun = () =>
  vi
    .mocked(invoke)
    .mock.calls.filter(([command]) => command === 'usage_track')
    .map(([, args]) => (args as { event: { command: string; via: string } }).event)
    .map(({ command, via }) => `${command} ${via}`);

it('reports a zoom that changed, by key or menu, and none at its bound', async () => {
  start();
  await saved(100);
  key('0');
  expect(commandsRun()).toEqual([]);
  key('=');
  await saved(110);
  runAction('zoom_out');
  await saved(100);
  key('-');
  await saved(90);
  runAction('zoom_reset');
  await saved(100);
  expect(commandsRun()).toEqual([
    'zoom_in key',
    'zoom_out menu',
    'zoom_out key',
    'zoom_reset menu',
  ]);
});
