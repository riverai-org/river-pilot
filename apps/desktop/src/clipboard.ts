import { invoke } from '@tauri-apps/api/core';
import { writeHtml, writeText } from '@tauri-apps/plugin-clipboard-manager';

const TESTING = import.meta.env.VITE_DESKTOP_TEST === '1';

declare global {
  interface Window {
    __riverPilotClipboard?: string;
    __riverPilotClipboardHtml?: string;
    __riverPilotClipboardImage?: { width: number; height: number };
    __riverPilotClipboardViolations?: string[];
  }
}

/** The only path to the clipboard. Under test it writes to memory, never to
 * the machine's clipboard. */
export async function copyText(text: string): Promise<void> {
  if (TESTING) {
    window.__riverPilotClipboard = text;
    window.__riverPilotClipboardHtml = undefined;
    return;
  }
  await writeText(text);
}

/**
 * Writes both clean semantic HTML (`text/html`) and plain text (`text/plain`)
 * to the clipboard so rich-text editors keep formatting while terminals and
 * plain text fields receive crisp plain text. Falls back to Web Clipboard /
 * `execCommand('copy')` if the native HTML bridge is unavailable.
 */
export async function copyRichText(plain: string, html?: string): Promise<void> {
  if (!html) return copyText(plain);
  if (TESTING) {
    window.__riverPilotClipboard = plain;
    window.__riverPilotClipboardHtml = html;
    return;
  }
  let nativeError: unknown;
  try {
    await writeHtml(html, plain);
    return;
  } catch (error) {
    nativeError = error;
  }
  if (await writeRichClipboardFallback(plain, html)) return;
  throw nativeError;
}

async function writeRichClipboardFallback(plain: string, html: string): Promise<boolean> {
  if (typeof window !== 'undefined' && window.__riverPilotClipboardViolations) return false;
  if (
    typeof ClipboardItem === 'function' &&
    typeof navigator !== 'undefined' &&
    typeof navigator.clipboard?.write === 'function'
  ) {
    try {
      await navigator.clipboard.write([
        new ClipboardItem({
          'text/plain': new Blob([plain], { type: 'text/plain' }),
          'text/html': new Blob([html], { type: 'text/html' }),
        }),
      ]);
      return true;
    } catch {
      // Fall through to execCommand('copy') fallback.
    }
  }
  if (typeof document !== 'undefined' && typeof document.execCommand === 'function') {
    return execCommandRichCopy(plain, html);
  }
  return false;
}

function execCommandRichCopy(plain: string, html: string): boolean {
  if (!document.body) return false;
  const selection = document.getSelection();
  const savedRanges: Range[] = [];
  if (selection) {
    for (let i = 0; i < selection.rangeCount; i++) {
      savedRanges.push(selection.getRangeAt(i).cloneRange());
    }
  }
  const scratch = document.createElement('span');
  scratch.textContent = plain;
  scratch.style.cssText =
    'position:fixed;left:-9999px;top:0;opacity:0;pointer-events:none;user-select:text;-webkit-user-select:text;';
  document.body.append(scratch);

  let wrote = false;
  const onCopy = (event: ClipboardEvent) => {
    if (!event.clipboardData) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    event.clipboardData.setData('text/plain', plain);
    event.clipboardData.setData('text/html', html);
    wrote = true;
  };
  document.addEventListener('copy', onCopy, true);
  try {
    if (selection) {
      const range = document.createRange();
      range.selectNodeContents(scratch);
      selection.removeAllRanges();
      selection.addRange(range);
    }
    return document.execCommand('copy') && wrote;
  } catch {
    return false;
  } finally {
    document.removeEventListener('copy', onCopy, true);
    scratch.remove();
    if (selection) {
      selection.removeAllRanges();
      for (const range of savedRanges) selection.addRange(range);
    }
  }
}

/** An image's pixels, as RGBA rows from the top left. */
export interface Pixels {
  rgba: Uint8Array;
  width: number;
  height: number;
}

/** Puts an image on the clipboard. Under test it records only the image's size. */
export async function copyImage({ rgba, width, height }: Pixels): Promise<void> {
  if (TESTING) {
    window.__riverPilotClipboardImage = { width, height };
    return;
  }
  await invoke('copy_image', rgba, {
    headers: { 'x-image-width': String(width), 'x-image-height': String(height) },
  });
}

/** Under test, any direct clipboard use is recorded for the test hooks to
 * fail on, and rejected so it never reaches the machine. */
export function forbidClipboard() {
  window.__riverPilotClipboardViolations = [];
  const refuse = (method: string) => () => {
    window.__riverPilotClipboardViolations?.push(
      `navigator.clipboard.${method} at ${new Error().stack ?? '?'}`,
    );
    return Promise.reject(new Error('Tests must not touch the system clipboard'));
  };
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value: {
      writeText: refuse('writeText'),
      readText: refuse('readText'),
      write: refuse('write'),
      read: refuse('read'),
    },
  });
}
