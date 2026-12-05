import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { flushDrafts } from './composerDrafts';
import { saveBeforeExit } from './quit';
import { report } from './report';

/** Reloads the page, dropping anything not yet on disk. */
export function reloadNow() {
  location.reload();
}

/**
 * Reloads the window once composer drafts and file edits are on disk, as
 * quitting does. A save that fails throws, and the window stays as it is.
 */
export async function reloadAfterSaving(
  reload: () => void = reloadNow,
  flush: () => Promise<void> = flushDrafts,
): Promise<void> {
  await saveBeforeExit(flush);
  reload();
}

/**
 * Answers River Pilot > Reload Window. The window tells the host it heard, so the
 * host does not offer to reload without saving, then saves and reloads. A
 * save that fails is logged and handed back to the host, which asks
 * whether to reload without saving.
 * Registered at startup, apart from React, so it still answers after a
 * render failure took the interface down.
 */
export function listenForReload(
  reload: () => void = reloadNow,
  flush: () => Promise<void> = flushDrafts,
) {
  return listen('river-pilot-reload', () => {
    void invoke('reload_heard').catch(() => {});
    reloadAfterSaving(reload, flush).catch((error: unknown) => {
      void report(error);
      void invoke('reload_save_failed').catch(() => {});
    });
  });
}
