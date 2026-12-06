import { invoke } from '@tauri-apps/api/core';
import { attachmentMediaType } from './attachmentPreviews';
import { fileHost } from './hosts';
import type { Attachment, Thread } from './types';

/** Saves `file` on the daemon that owns `thread`, where the message that carries it is read. */
export async function saveAttachment(
  file: File,
  thread: Pick<Thread, 'host'>,
): Promise<Attachment> {
  const host = fileHost(thread);
  return invoke<Attachment>('save_attachment', new Uint8Array(await file.arrayBuffer()), {
    headers: {
      'x-attachment-name': asciiJson(file.name || 'pasted.png'),
      'x-attachment-type': asciiJson(attachmentMediaType(file)),
      ...(host ? { 'x-attachment-host': asciiJson(host) } : {}),
    },
  });
}

/** `value` as JSON with only ASCII characters, as an IPC header needs. */
export function asciiJson(value: string) {
  return JSON.stringify(value).replace(
    /[\u007f-\uffff]/g,
    (char) => `\\u${char.charCodeAt(0).toString(16).padStart(4, '0')}`,
  );
}
