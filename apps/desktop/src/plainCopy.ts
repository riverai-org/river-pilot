import type { ClipboardEvent } from 'react';
import { selectionClipboard } from './richCopy';

/**
 * Plain text of the selection inside `container`: table cells become
 * tab-separated columns and newline-separated rows (without hidden TeX
 * annotations or UI chrome), and anything outside editable fields stays plain
 * text.
 */
export function plainSelection(container: HTMLElement): string | undefined {
  return selectionClipboard(container)?.plain;
}

/**
 * Copies a selection inside `event.currentTarget` as plain text only.
 */
export function copyPlain(event: ClipboardEvent<HTMLElement>) {
  const text = plainSelection(event.currentTarget);
  if (text === undefined) return;
  event.preventDefault();
  event.clipboardData.setData('text/plain', text);
}
