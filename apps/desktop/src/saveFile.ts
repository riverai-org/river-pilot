import { invoke } from '@tauri-apps/api/core';
import { asciiJson } from './attachments';

const TESTING = import.meta.env.VITE_DESKTOP_TEST === '1';

declare global {
  interface Window {
    __riverPilotSaved?: { name: string; bytes: number }[];
  }
}

/**
 * Saves `content` where the user chooses in the save dialog, which suggests
 * `name` in Downloads. Resolves to the saved path, or `null` when the user
 * cancels. Under test no dialog opens: the save is recorded in memory.
 */
export async function saveFile(name: string, content: Uint8Array | string): Promise<string | null> {
  const bytes = typeof content === 'string' ? new TextEncoder().encode(content) : content;
  if (TESTING) {
    (window.__riverPilotSaved ??= []).push({ name, bytes: bytes.length });
    return `/saved/${name}`;
  }
  return invoke<string | null>('save_file', bytes, { headers: { 'x-file-name': asciiJson(name) } });
}

/** Saves a copy of a message's attachment where the user chooses; `null` when cancelled. */
export async function saveAttachmentAs(path: string, name: string): Promise<string | null> {
  if (TESTING) {
    (window.__riverPilotSaved ??= []).push({ name, bytes: 0 });
    return `/saved/${name}`;
  }
  return invoke<string | null>('save_attachment_as', { path, name });
}
