import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { requireDurableFileDrafts } from './fileDrafts';

// Startup has no editable buffers. App replaces this before its first paint,
// and retains the guarded handler even if it later unmounts.
let handleQuit: () => Promise<unknown> = () => invoke('quit');

export function setQuitHandler(handler: () => Promise<unknown>) {
  handleQuit = handler;
}

export function listenForQuit() {
  return listen('river-pilot-quit', () => {
    void handleQuit().catch((error: unknown) => console.error('River Pilot could not quit', error));
  });
}

/** Flush chat drafts, then refuse to continue while any file edit exists only in memory. */
export async function saveBeforeExit(flushDrafts: () => Promise<void>): Promise<void> {
  await flushDrafts();
  requireDurableFileDrafts();
}

export async function quitAfterSaving(
  flushDrafts: () => Promise<void>,
  confirm: () => Promise<boolean>,
  quit: () => Promise<unknown>,
): Promise<void> {
  await saveBeforeExit(flushDrafts);
  if (!(await confirm())) return;
  await saveBeforeExit(flushDrafts);
  await quit();
}
