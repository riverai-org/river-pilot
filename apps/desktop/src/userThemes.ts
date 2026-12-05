import { useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { report } from './report';
import {
  readUserTheme,
  type ThemeProblem,
  type UnreadableTheme,
  type UserTheme,
} from './userTheme';

/**
 * The themes in the user's themes folder, as the host last listed them. The
 * host hands over each file's text, or why it could not; reading the text is
 * the window's (`readUserTheme`).
 */
export interface UserThemes {
  /** The folder, for Settings to name. Empty until the host has answered. */
  folder: string;
  themes: UserTheme[];
  unreadable: UnreadableTheme[];
}

/** What `user_themes` answers. */
interface Listing {
  folder: string;
  files: ({ name: string } & ({ text: string } | { problem: ThemeProblem }))[];
}

/**
 * The chosen theme is kept here too, as a theme file of its own, so the
 * window opens in it before the host has listed the folder.
 */
const KEPT = 'river-pilot-user-theme';

function kept(): UserTheme[] {
  const saved = localStorage.getItem(KEPT);
  if (!saved) return [];
  try {
    const { file, text } = JSON.parse(saved) as { file: unknown; text: unknown };
    if (typeof file !== 'string' || typeof text !== 'string') return [];
    const read = readUserTheme(file, text);
    return 'theme' in read ? [read.theme] : [];
  } catch {
    return [];
  }
}

let current: UserThemes | undefined;
const listeners = new Set<() => void>();

export function userThemes(): UserThemes {
  current ??= { folder: '', themes: kept(), unreadable: [] };
  return current;
}

export function userTheme(file: string): UserTheme | undefined {
  return userThemes().themes.find((theme) => theme.file === file);
}

export function onUserThemes(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useUserThemes(): UserThemes {
  return useSyncExternalStore(onUserThemes, userThemes);
}

/** Keeps the chosen theme for the next start. */
export function keepUserTheme({ file, ...text }: UserTheme) {
  localStorage.setItem(KEPT, JSON.stringify({ file, text: JSON.stringify(text) }));
}

/** The chosen file is gone, so the next start must not open in it. */
export function forgetUserTheme() {
  localStorage.removeItem(KEPT);
}

/** Lists the folder again. A file that is not a theme is listed as that; only a host that cannot list is an error. */
export async function refreshUserThemes() {
  try {
    const { folder, files } = await invoke<Listing>('user_themes');
    const next: UserThemes = { folder, themes: [], unreadable: [] };
    for (const file of files) {
      const read: ReturnType<typeof readUserTheme> =
        'text' in file
          ? readUserTheme(file.name, file.text)
          : { unreadable: { file: file.name, problem: file.problem } };
      if ('theme' in read) next.themes.push(read.theme);
      else next.unreadable.push(read.unreadable);
    }
    current = next;
    for (const listener of listeners) listener();
  } catch (error) {
    void report(error);
  }
}
