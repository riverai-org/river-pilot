// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { applyPalette, choosePalette, currentPalette, savedPalette } from '../src/colorTheme';

const native = vi.hoisted(() => ({ setEffects: vi.fn(), clearEffects: vi.fn() }));
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => native,
  Effect: { Sidebar: 'sidebar' },
  EffectState: { FollowsWindowActiveState: 'followsWindowActiveState' },
}));

/** Lets the window answer what it was asked. */
const answered = () => new Promise((resolve) => setTimeout(resolve));
const seeThrough = () => 'vibrancy' in document.documentElement.dataset;

beforeEach(() => {
  native.setEffects.mockResolvedValue(undefined);
  native.clearEffects.mockResolvedValue(undefined);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
  });
});

afterEach(async () => {
  applyPalette('river-pilot');
  await answered();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

test('River Pilot is the stylesheet itself: no attribute', () => {
  applyPalette('mac');
  expect(document.documentElement.dataset.palette).toBe('mac');
  applyPalette('river-pilot');
  expect(document.documentElement.hasAttribute('data-palette')).toBe(false);
});

test('a new install opens in Mac; a choice is saved, and survives a value it does not know', () => {
  expect(currentPalette()).toBe('mac');
  choosePalette('sakura');
  expect(currentPalette()).toBe('sakura');
  expect(document.documentElement.dataset.palette).toBe('sakura');
  choosePalette('river-pilot');
  expect(currentPalette()).toBe('river-pilot');
  localStorage.setItem('river-pilot-palette', 'a theme from a newer build');
  expect(savedPalette()).toBeNull();
  expect(currentPalette()).toBe('mac');
});

test('a theme on glass shows the desktop through its chrome once the window can blur it', async () => {
  applyPalette('mac');
  expect(seeThrough()).toBe(false);
  await answered();
  expect(native.setEffects).toHaveBeenCalledExactlyOnceWith({
    effects: ['sidebar'],
    state: 'followsWindowActiveState',
  });
  expect(seeThrough()).toBe(true);
  applyPalette('river-pilot');
  // Solid at once: River Pilot is not drawn over a blur.
  expect(seeThrough()).toBe(false);
  await answered();
  expect(native.clearEffects).toHaveBeenCalledOnce();
});

test('Mac and Sakura share the one blur: moving between them asks for nothing more', async () => {
  applyPalette('sakura');
  await answered();
  expect(seeThrough()).toBe(true);
  applyPalette('mac');
  await answered();
  expect(seeThrough()).toBe(true);
  expect(native.setEffects).toHaveBeenCalledOnce();
  expect(native.clearEffects).not.toHaveBeenCalled();
});

test('a theme on glass stays solid where the window cannot blur', async () => {
  native.setEffects.mockRejectedValue(new Error('window.set_effects not allowed'));
  applyPalette('sakura');
  await answered();
  expect(document.documentElement.dataset.palette).toBe('sakura');
  expect(seeThrough()).toBe(false);
  applyPalette('river-pilot');
  await answered();
  expect(native.clearEffects).not.toHaveBeenCalled();
});

test('River Pilot asks the window for nothing', async () => {
  applyPalette('river-pilot');
  await answered();
  expect(native.setEffects).not.toHaveBeenCalled();
  expect(native.clearEffects).not.toHaveBeenCalled();
});

test('pointing across the themes leaves the window as the last one asked', async () => {
  applyPalette('mac');
  applyPalette('river-pilot');
  applyPalette('mac');
  applyPalette('river-pilot');
  await answered();
  expect(seeThrough()).toBe(false);
  expect(native.setEffects).toHaveBeenCalledTimes(2);
  expect(native.clearEffects).toHaveBeenCalledTimes(2);
  applyPalette('mac');
  await answered();
  expect(seeThrough()).toBe(true);
});
