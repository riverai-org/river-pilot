import type { FileBuffer } from './fileBuffer';

const drafts = new Map<string, FileBuffer>();
export const unsavedDraftErrors = new Map<string, string>();

/**
 * The draft kept for `path`, from memory or storage. `legacy` is the key a
 * window from before hosts kept the same file's draft under (the attached
 * host's ssh label in place of its id); a draft found there moves to `path`.
 */
export function recoverFileDraft(
  path: string,
  storage: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>,
  legacy?: string,
): FileBuffer | undefined {
  const memory = drafts.get(path);
  if (memory) return memory;
  const text = storage.getItem(`river-pilot-file-draft-${path}`);
  if (text) return JSON.parse(text) as FileBuffer;
  if (!legacy || legacy === path) return undefined;
  const moved = storage.getItem(`river-pilot-file-draft-${legacy}`);
  if (!moved) return undefined;
  storage.setItem(`river-pilot-file-draft-${path}`, moved);
  storage.removeItem(`river-pilot-file-draft-${legacy}`);
  return JSON.parse(moved) as FileBuffer;
}

export function preserveFileDraft(
  path: string,
  buffer: FileBuffer,
  storage: Pick<Storage, 'setItem' | 'removeItem'>,
): string {
  const dirty = buffer.retainText || buffer.text !== buffer.base.content;
  if (dirty) drafts.set(path, buffer);
  else drafts.delete(path);
  try {
    if (dirty) storage.setItem(`river-pilot-file-draft-${path}`, JSON.stringify(buffer));
    else storage.removeItem(`river-pilot-file-draft-${path}`);
    unsavedDraftErrors.delete(path);
    return '';
  } catch (error) {
    const message = `Could not preserve the file draft: ${String(error)}. Your edits remain in memory; save before closing River Pilot.`;
    if (dirty) unsavedDraftErrors.set(path, message);
    else unsavedDraftErrors.delete(path);
    return message;
  }
}

/** Throw while any dirty file editor's text exists only in memory. */
export function requireDurableFileDrafts() {
  if (!unsavedDraftErrors.size) return;
  const paths = [...unsavedDraftErrors.keys()].join(', ');
  throw new Error(
    `Unsaved edits to ${paths} exist only in memory because their recovery copy could not be written. Save or revert them before quitting or updating River Pilot.`,
  );
}
