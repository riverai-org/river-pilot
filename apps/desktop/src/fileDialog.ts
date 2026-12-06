import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';

export interface OpenFileDialogOptions {
  title?: string;
  defaultPath?: string;
  directory?: boolean;
  multiple?: boolean;
}

function shouldUseLinuxPortalDialog(): boolean {
  return (
    typeof navigator !== 'undefined' &&
    navigator.platform.toLowerCase().includes('linux') &&
    typeof window !== 'undefined' &&
    '__TAURI_INTERNALS__' in window
  );
}

/**
 * Opens a native file or folder picker. On Linux inside Tauri, routes through
 * the host `pick_path` command (`xdg-desktop-portal` with a parented,
 * bounded-size GTK fallback) instead of `rfd`'s unparented GTK3 file chooser.
 */
export async function openFileDialog(
  options: OpenFileDialogOptions & { multiple: true },
): Promise<string[] | null>;
export async function openFileDialog(
  options?: OpenFileDialogOptions & { multiple?: false },
): Promise<string | null>;
export async function openFileDialog(
  options: OpenFileDialogOptions = {},
): Promise<string | string[] | null> {
  if (shouldUseLinuxPortalDialog()) {
    return invoke<string | string[] | null>('pick_path', { options });
  }
  return open(options);
}
