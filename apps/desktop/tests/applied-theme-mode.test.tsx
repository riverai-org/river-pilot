// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { AppliedThemeMode } from '../src/AppliedThemeMode';
import { chooseThemeMode, type ThemeMode } from '../src/themeMode';

const native = vi.hoisted(() => ({ setTheme: vi.fn() }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => native }));

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
let system: EventTarget & { matches: boolean };
const fail = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  system = Object.assign(new EventTarget(), { matches: false });
  vi.stubGlobal('matchMedia', () => system);
  native.setTheme.mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  delete document.documentElement.dataset.theme;
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

async function render() {
  await act(async () => root.render(<AppliedThemeMode fail={fail} />));
}

async function choose(mode: ThemeMode) {
  await act(async () => chooseThemeMode(mode));
}

async function systemTheme(dark: boolean) {
  await act(async () => {
    system.matches = dark;
    system.dispatchEvent(new Event('change'));
  });
}

it.each([false, true])('with no saved mode, follows the system (dark=%s)', async (dark) => {
  system.matches = dark;
  await render();
  expect(native.setTheme).toHaveBeenLastCalledWith(null);
  expect(document.documentElement.dataset.theme).toBe(dark ? 'dark' : 'light');
  await systemTheme(!dark);
  expect(document.documentElement.dataset.theme).toBe(dark ? 'light' : 'dark');
  expect(localStorage.getItem('river-pilot-theme')).toBeNull();
  expect(native.setTheme).toHaveBeenCalledTimes(1);
});

it.each(['light', 'dark'])('keeps a saved %s mode whatever the system does', async (theme) => {
  localStorage.setItem('river-pilot-theme', theme);
  await render();
  expect(native.setTheme).toHaveBeenLastCalledWith(theme);
  await systemTheme(true);
  await systemTheme(false);
  expect(document.documentElement.dataset.theme).toBe(theme);
});

it.each(['light', 'dark'] as const)(
  'goes back to following the system from %s, even where that looks the same',
  async (theme) => {
    localStorage.setItem('river-pilot-theme', theme);
    system.matches = theme === 'dark';
    await render();
    await choose(null);
    expect(native.setTheme).toHaveBeenLastCalledWith(null);
    expect(document.documentElement.dataset.theme).toBe(theme);
    await systemTheme(theme !== 'dark');
    expect(document.documentElement.dataset.theme).not.toBe(theme);
  },
);

it('applies a mode chosen elsewhere in the window, and keeps it on remount', async () => {
  await render();
  await choose('dark');
  expect(document.documentElement.dataset.theme).toBe('dark');
  expect(native.setTheme).toHaveBeenLastCalledWith('dark');
  await systemTheme(false);
  expect(document.documentElement.dataset.theme).toBe('dark');
  await act(async () => root.unmount());
  root = createRoot(container);
  await render();
  expect(document.documentElement.dataset.theme).toBe('dark');
});

it("follows another window's choice and removes both listeners on unmount", async () => {
  localStorage.setItem('river-pilot-theme', 'light');
  const removeSystem = vi.spyOn(system, 'removeEventListener');
  const removeStorage = vi.spyOn(window, 'removeEventListener');
  await render();
  await act(async () => {
    localStorage.removeItem('river-pilot-theme');
    window.dispatchEvent(new Event('storage'));
  });
  expect(native.setTheme).toHaveBeenLastCalledWith(null);
  await act(async () => {
    localStorage.setItem('river-pilot-theme', 'dark');
    window.dispatchEvent(new Event('storage'));
  });
  expect(document.documentElement.dataset.theme).toBe('dark');
  expect(native.setTheme).toHaveBeenLastCalledWith('dark');
  await act(async () => root.unmount());
  expect(removeSystem).toHaveBeenCalledWith('change', expect.any(Function));
  expect(removeStorage).toHaveBeenCalledWith('storage', expect.any(Function));
  root = createRoot(container);
  removeStorage.mockRestore();
});

it('changes the window without waiting for native appearance and reports native failures', async () => {
  await render();
  let reject!: (error: Error) => void;
  native.setTheme.mockImplementationOnce(
    () =>
      new Promise<void>((_resolve, fail) => {
        reject = fail;
      }),
  );
  await choose('dark');
  expect(document.documentElement.dataset.theme).toBe('dark');
  const error = new Error('Native appearance unavailable');
  await act(async () => reject(error));
  expect(fail).toHaveBeenCalledWith(error);
});
