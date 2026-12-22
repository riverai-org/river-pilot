import { useSyncExternalStore } from 'react';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { imeKey } from './keys';
import { ranVia, trackCommand } from './usage';
import type { KeyAction } from './types';

const STORAGE_KEY = 'river-pilot-ui-zoom';
const MIN = 50;
const MAX = 200;

/** The sizes Settings offers; the shortcuts step through the same ones. */
export const UI_ZOOMS = Array.from({ length: (MAX - MIN) / 10 + 1 }, (_, step) => MIN + step * 10);

// The zoom the window asked for last, and how Settings asks for another.
let shown = 100;
let request: ((percent: number) => void) | null = null;
const listeners = new Set<() => void>();
function show(percent: number) {
  shown = percent;
  for (const listener of listeners) listener();
}
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** The window's zoom in percent. */
export function useUiZoom(): number {
  return useSyncExternalStore(subscribe, () => shown);
}

/** Zooms the window as the shortcuts do. Does nothing before the window attaches its zoom. */
export function setUiZoom(percent: number) {
  request?.(percent);
}

/** Page zoom scales every pane and keeps layout and pointer coordinates in sync. */
export function attachUiZoom(
  actionForKey: (event: KeyboardEvent) => KeyAction | undefined,
  fail: (error: unknown) => void,
) {
  const saved = Number(localStorage.getItem(STORAGE_KEY));
  let requested = Number.isFinite(saved) && saved >= MIN && saved <= MAX ? saved : 100;
  let applied = 100;
  let active = true;
  let pending = Promise.resolve();
  let revision = 0;
  const apply = (percent: number) => {
    const attempt = ++revision;
    pending = pending.then(async () => {
      if (!active) return;
      // Native window buttons do not zoom with the page.
      const root = document.documentElement.style;
      root.setProperty('--ui-zoom', String(Math.min(applied, percent) / 100));
      try {
        await getCurrentWebview().setZoom(percent / 100);
        applied = percent;
        root.setProperty('--ui-zoom', String(percent / 100));
        localStorage.setItem(STORAGE_KEY, String(percent));
      } catch (error) {
        root.setProperty('--ui-zoom', String(applied / 100));
        if (revision === attempt) {
          requested = applied;
          show(requested);
        }
        fail(`Could not change UI zoom: ${String(error)}`);
      }
    });
  };
  apply(requested);
  show(requested);
  const change = (next: number) => {
    if (next === requested) return;
    requested = next;
    show(next);
    apply(next);
  };
  request = change;

  const key = (event: KeyboardEvent) => {
    if (event.defaultPrevented || imeKey(event)) return;
    const action = actionForKey(event);
    let next: number;
    switch (action) {
      case 'zoom_in':
        next = Math.min(MAX, requested + 10);
        break;
      case 'zoom_out':
        next = Math.max(MIN, requested - 10);
        break;
      case 'zoom_reset':
        next = 100;
        break;
      default:
        return;
    }
    event.preventDefault();
    // At its bound the zoom does not change: nothing runs.
    if (next === requested) return;
    trackCommand(action, ranVia(event));
    change(next);
  };
  window.addEventListener('keydown', key);
  return () => {
    active = false;
    if (request === change) request = null;
    window.removeEventListener('keydown', key);
  };
}
