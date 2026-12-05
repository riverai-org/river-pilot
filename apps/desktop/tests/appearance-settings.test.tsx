// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { AppearanceSettings } from '../src/AppearanceSettings';
import { resolve } from '../src/keys';
import { AppliedThemeMode } from '../src/AppliedThemeMode';
import { chooseThemeMode } from '../src/themeMode';
import { defaultConfig } from '../src/types';
import { attachUiZoom } from '../src/uiZoom';

const native = vi.hoisted(() => ({
  setTheme: vi.fn(),
  setEffects: vi.fn(),
  clearEffects: vi.fn(),
  setZoom: vi.fn(),
}));
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => native,
  Effect: { Sidebar: 'sidebar' },
  EffectState: { FollowsWindowActiveState: 'followsWindowActiveState' },
}));
vi.mock('@tauri-apps/api/webview', () => ({ getCurrentWebview: () => native }));

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
let stopZoom: () => void;
const fail = vi.fn();

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.stubGlobal('matchMedia', () => Object.assign(new EventTarget(), { matches: false }));
  for (const call of Object.values(native)) call.mockResolvedValue(undefined);
  stopZoom = attachUiZoom((event) => resolve(defaultConfig, event)?.action, fail);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  // The Settings page, with what applies its mode to the window.
  await act(async () =>
    root.render(
      <>
        <AppliedThemeMode fail={fail} />
        <AppearanceSettings zoomKeys={{ in: '⌘=', out: '⌘-' }} />
      </>,
    ),
  );
});

afterEach(async () => {
  await act(async () => root.unmount());
  stopZoom();
  container.remove();
  delete document.documentElement.dataset.theme;
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

const modeTiles = () =>
  container.querySelectorAll<HTMLButtonElement>('[aria-label="Mode"] [role="radio"]');
const modes = () => [...modeTiles()].map((tile) => tile.getAttribute('aria-checked') === 'true');
const mode = (index: number) => modeTiles()[index];
const zoom = () => container.querySelector<HTMLSelectElement>('[data-search="river-pilot-ui-zoom"]')!;

it('sets the mode of the window, and shows a mode chosen elsewhere', async () => {
  expect(modes()).toEqual([true, false, false]);
  await act(async () => mode(2).click());
  expect(document.documentElement.dataset.theme).toBe('dark');
  expect(localStorage.getItem('river-pilot-theme')).toBe('dark');
  expect(native.setTheme).toHaveBeenLastCalledWith('dark');

  await act(async () => chooseThemeMode('light'));
  expect(modes()).toEqual([false, true, false]);

  await act(async () => mode(0).click());
  expect(localStorage.getItem('river-pilot-theme')).toBeNull();
  expect(native.setTheme).toHaveBeenLastCalledWith(null);
});

it('zooms the window from the text size menu, and shows what a shortcut chose', async () => {
  expect(zoom().value).toBe('100');
  await act(async () => {
    zoom().value = '120';
    zoom().dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(zoom().value).toBe('120');
  await vi.waitFor(() => {
    expect(native.setZoom).toHaveBeenLastCalledWith(1.2);
    expect(localStorage.getItem('river-pilot-ui-zoom')).toBe('120');
  });

  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: '-', metaKey: true, bubbles: true, cancelable: true }),
    );
  });
  expect(zoom().value).toBe('110');
});

it('shows the size the window keeps when it refuses a zoom', async () => {
  native.setZoom.mockRejectedValueOnce(new Error('no zoom here'));
  await act(async () => {
    zoom().value = '150';
    zoom().dispatchEvent(new Event('change', { bubbles: true }));
  });
  await vi.waitFor(() => expect(fail).toHaveBeenCalledOnce());
  await act(async () => {});
  expect(zoom().value).toBe('100');
});
