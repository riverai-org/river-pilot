import { useSyncExternalStore } from 'react';

/** Light or dark; `null` follows the system. */
export type ThemeMode = 'light' | 'dark' | null;

const KEY = 'river-pilot-theme';
const listeners = new Set<() => void>();

function savedMode(): ThemeMode {
  const saved = localStorage.getItem(KEY);
  return saved === 'light' || saved === 'dark' ? saved : null;
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  // Another window's choice arrives as a storage event.
  window.addEventListener('storage', listener);
  return () => {
    listeners.delete(listener);
    window.removeEventListener('storage', listener);
  };
}

export function chooseThemeMode(mode: ThemeMode) {
  // Absence already means system theme, including in older builds and bootstrap.
  if (mode === null) localStorage.removeItem(KEY);
  else localStorage.setItem(KEY, mode);
  for (const listener of listeners) listener();
}

/** The saved mode, the same in the title bar and in Settings. */
export function useThemeMode(): ThemeMode {
  return useSyncExternalStore(subscribe, savedMode);
}
