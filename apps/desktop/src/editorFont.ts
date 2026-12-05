import { useSyncExternalStore } from 'react';

const KEY = 'river-pilot-editor-font';
const CHANGED = 'river-pilot-editor-font-changed';
export const defaultEditorFont =
  'ui-monospace, SFMono-Regular, "SF Mono", Menlo, Monaco, "Cascadia Mono", "Segoe UI Mono", Consolas, "Ubuntu Sans Mono", "Ubuntu Mono", "Adwaita Mono", "Noto Sans Mono", "DejaVu Sans Mono", "Liberation Mono", monospace';

function savedFont() {
  return localStorage.getItem(KEY) ?? '';
}

function subscribe(changed: () => void) {
  window.addEventListener('storage', changed);
  window.addEventListener(CHANGED, changed);
  return () => {
    window.removeEventListener('storage', changed);
    window.removeEventListener(CHANGED, changed);
  };
}

export function useEditorFont() {
  return useSyncExternalStore(subscribe, savedFont);
}

export function setEditorFont(font: string) {
  // Installed fonts belong to this desktop, not the daemon's host or config schema.
  if (font) localStorage.setItem(KEY, font);
  else localStorage.removeItem(KEY);
  window.dispatchEvent(new Event(CHANGED));
}

export function editorFontFamily(font: string) {
  if (!font) return defaultEditorFont;
  const escaped = font.replace(/["\\\n\r\f]/g, (char) => `\\${char.codePointAt(0)!.toString(16)} `);
  return `"${escaped}", ${defaultEditorFont}`;
}
