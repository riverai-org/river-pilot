// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from 'vitest';

const invoke = vi.fn(async () => undefined);
vi.mock('@tauri-apps/api/core', () => ({ invoke }));

const host = window as unknown as Record<string, unknown>;

beforeEach(() => {
  vi.resetModules();
  invoke.mockClear();
});
afterEach(() => {
  delete host.__TAURI_INTERNALS__;
});

test("the Dock wears the theme's icon while the theme is worn, and the app's own after", async () => {
  host.__TAURI_INTERNALS__ = {};
  const { wearDockIcon } = await import('../src/sortie/wear');
  wearDockIcon(true);
  expect(invoke).toHaveBeenLastCalledWith('set_dock_icon', { theme: 'sortie' });
  wearDockIcon(false);
  expect(invoke).toHaveBeenLastCalledWith('set_dock_icon', { theme: null });
});

test('a window with no host behind it asks nothing, and a host that refuses is let be', async () => {
  const { wearDockIcon } = await import('../src/sortie/wear');
  wearDockIcon(true);
  expect(invoke).not.toHaveBeenCalled();

  host.__TAURI_INTERNALS__ = {};
  invoke.mockRejectedValueOnce(new Error('no such command'));
  expect(() => wearDockIcon(true)).not.toThrow();
  await Promise.resolve();
});
