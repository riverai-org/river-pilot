// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from 'vitest';
import {
  applyFullScreenPreference,
  edgeToEdgeFullScreen,
  setEdgeToEdgeFullScreen,
} from '../src/fullScreenPreference';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));

beforeEach(() => {
  localStorage.clear();
  native.invoke.mockReset();
  native.invoke.mockResolvedValue(undefined);
});

it('uses native full screen until this Mac opts in to edge to edge', async () => {
  expect(edgeToEdgeFullScreen()).toBe(false);
  await applyFullScreenPreference();
  expect(native.invoke).toHaveBeenLastCalledWith('set_edge_to_edge_full_screen', {
    enabled: false,
  });

  await setEdgeToEdgeFullScreen(true);
  expect(native.invoke).toHaveBeenLastCalledWith('set_edge_to_edge_full_screen', {
    enabled: true,
  });
  expect(edgeToEdgeFullScreen()).toBe(true);
  await applyFullScreenPreference();
  expect(native.invoke).toHaveBeenLastCalledWith('set_edge_to_edge_full_screen', {
    enabled: true,
  });
});

it('reads a saved edge choice as edge and anything else as native', () => {
  localStorage.setItem('river-pilot-full-screen', 'edge');
  expect(edgeToEdgeFullScreen()).toBe(true);
  localStorage.setItem('river-pilot-full-screen', 'native');
  expect(edgeToEdgeFullScreen()).toBe(false);
  localStorage.setItem('river-pilot-full-screen', 'sideways');
  expect(edgeToEdgeFullScreen()).toBe(false);
});

it('keeps the saved choice when the window rejects a new one', async () => {
  native.invoke.mockRejectedValueOnce(new Error('window gone'));
  await expect(setEdgeToEdgeFullScreen(true)).rejects.toThrow('window gone');
  expect(edgeToEdgeFullScreen()).toBe(false);
});
