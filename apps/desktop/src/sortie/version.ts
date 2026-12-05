import { useSyncExternalStore } from 'react';

/**
 * The versions of Sortie, chosen from the tabs in the title bar
 * (`versions.ts`):
 *
 * - `default`, which the tabs call Full: the window for work. Nothing blinks, flickers or glows; a
 *   faint figure of the open thread's turn stands behind the conversation, at
 *   work and at rest, and can be turned to in place of the text
 *   (`watch.ts`); the Chief of Staff's thread keeps the fleet's readouts.
 * - `calm`: no display behind the conversation at all and nothing moving in
 *   the thread list. The Overview keeps its picture.
 *
 * The root says which is worn (`data-sortie-version`), the stylesheet and the
 * displays read it there, and the choice is saved on this device.
 */
export const VERSIONS = [
  {
    id: 'default',
    name: 'Full',
    about: "The open thread's turn drawn faintly behind the chat; nothing blinks",
  },
  { id: 'calm', name: 'Calm', about: 'No display behind the chat, nothing moving in the list' },
] as const;

export type Version = (typeof VERSIONS)[number]['id'];

const KEY = 'river-pilot-sortie-version';
const listeners = new Set<() => void>();

const known = (value: string | null | undefined): Version | undefined =>
  VERSIONS.find((version) => version.id === value)?.id;

/** The version worn: the root's, or the one saved, or the default. A choice of a version since
 * taken away is the default too. */
export function sortieVersion(): Version {
  return (
    known(document.documentElement.dataset.sortieVersion) ??
    known(localStorage.getItem(KEY)) ??
    'default'
  );
}

/** Wears `version` and keeps the choice. */
export function chooseVersion(version: Version) {
  localStorage.setItem(KEY, version);
  document.documentElement.dataset.sortieVersion = version;
  for (const listener of listeners) listener();
}

/** Marks the root with the version worn, or takes the mark away with the theme. */
export function wearVersion(on: boolean) {
  if (on) document.documentElement.dataset.sortieVersion = sortieVersion();
  else delete document.documentElement.dataset.sortieVersion;
  for (const listener of listeners) listener();
}

export function onVersion(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useSortieVersion(): Version {
  return useSyncExternalStore(onVersion, sortieVersion);
}
