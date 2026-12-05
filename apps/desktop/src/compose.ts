import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useSyncExternalStore } from 'react';
import { loadDrafts, type StoredDraft } from './composerDrafts';
import { followOutbox, loadOutbox } from './outbox';

let committed = false;
const committedListeners = new Set<() => void>();
let resolveCommitted!: () => void;
const committedPromise = new Promise<void>((resolve) => (resolveCommitted = resolve));

function commit() {
  if (committed) return;
  committed = true;
  resolveCommitted();
  for (const listener of committedListeners) listener();
}

/**
 * Whether the installer can no longer roll this launch back to a build
 * that cannot read this build's drafts. The composer takes no edits until
 * then, usually well under a second after startup.
 */
export function useLaunchCommitted() {
  return useSyncExternalStore(
    (listener) => {
      committedListeners.add(listener);
      return () => committedListeners.delete(listener);
    },
    () => committed,
  );
}

/** Resolves once the launch is committed; see `useLaunchCommitted`. */
export const launchCommitted = () => committedPromise;

/** Reads this machine's composer drafts and outbox before the first render. */
export async function loadCompose() {
  await listen('river-pilot-launch-committed', commit);
  if (await invoke<boolean>('launch_committed')) commit();
  await followOutbox();
  const saved = await invoke<{
    drafts: StoredDraft[];
    pending: Parameters<typeof loadOutbox>[0];
    answers: Parameters<typeof loadOutbox>[1];
  }>('compose_load');
  loadDrafts(saved.drafts);
  loadOutbox(saved.pending, saved.answers);
}
