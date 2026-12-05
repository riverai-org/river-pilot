import { invoke } from '@tauri-apps/api/core';
import { storedPreference } from './storedPreference';

/** This Mac's choice, like UI zoom: a display preference, not a host setting. */
const fullScreen = storedPreference('river-pilot-full-screen', (saved) =>
  saved === 'edge' ? 'edge' : 'native',
);

/**
 * Whether full screen on a display with a camera housing covers the band
 * beside the camera instead of using macOS full screen. Off unless this Mac
 * opted in.
 */
export function edgeToEdgeFullScreen() {
  return fullScreen.get() === 'edge';
}

export function useEdgeToEdgeFullScreen() {
  return fullScreen.use() === 'edge';
}

/** Tells the window which full screen its green button and menu item enter. */
export function applyFullScreenPreference(enabled = edgeToEdgeFullScreen()) {
  return invoke('set_edge_to_edge_full_screen', { enabled });
}

export async function setEdgeToEdgeFullScreen(enabled: boolean) {
  await applyFullScreenPreference(enabled);
  fullScreen.set(enabled ? 'edge' : 'native');
}
