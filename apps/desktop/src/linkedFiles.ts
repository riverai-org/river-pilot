/**
 * Files a message links but does not hold. A link to a saved attachment names
 * its file by the SHA-256 the host saved it under, so a message cut or copied
 * from one thread and pasted into another, or into the same thread after its
 * window lost what it had, brings its files with it. A message carries files
 * from its thread's host: the file is found there, or, for a picture saved on
 * another host this window reaches, copied there.
 */

import { invoke } from '@tauri-apps/api/core';
import { isPicture } from './attachmentPreviews';
import type { LinkedContent } from './attachmentReferences';
import { saveAttachment } from './attachments';
import { fileHost, fileHosts } from './hosts';
import type { Attachment, Thread } from './types';

/** A linked file found for a message, with its picture when one was read. */
export interface LinkedFile {
  file: Attachment;
  preview?: string;
}

const TYPES: Record<string, string> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  svg: 'image/svg+xml',
  pdf: 'application/pdf',
  json: 'application/json',
  csv: 'text/csv',
  txt: 'text/plain',
  md: 'text/markdown',
  log: 'text/plain',
};

/** The media type a saved file's extension says it holds. */
export function mediaTypeOf(path: string): string {
  const extension = /\.([^./]+)$/.exec(path)?.[1].toLowerCase();
  return (extension && TYPES[extension]) || 'application/octet-stream';
}

const finding = new Map<string, Promise<LinkedFile>>();

/**
 * The file `linked` names, for a message in `thread`: the first of its paths
 * found. A second call for the same file in the same thread while the first
 * runs shares its answer.
 */
export function findLinkedFile(
  linked: LinkedContent,
  thread: Pick<Thread, 'id' | 'host'>,
): Promise<LinkedFile> {
  const key = [thread.id, ...linked.targets].join('\n');
  let found = finding.get(key);
  if (!found) {
    found = find(linked, thread).finally(() => finding.delete(key));
    finding.set(key, found);
  }
  return found;
}

async function find(
  { label: name, targets }: LinkedContent,
  thread: Pick<Thread, 'host'>,
): Promise<LinkedFile> {
  const home = fileHost(thread);
  let cause: unknown;
  for (const path of targets) {
    const here = await lookUp(path, home).catch((error: unknown) => {
      cause ??= error;
      return undefined;
    });
    if (here) return { file: { path, name, mediaType: here.mediaType }, preview: here.url };
  }
  // A picture on another host is read there and saved on this thread's.
  for (const path of targets.filter(mayBePicture))
    for (const host of fileHosts()) {
      if (host === home) continue;
      const picture = await readPicture(path, host).catch(() => undefined);
      if (!picture) continue;
      const bytes = Uint8Array.from(atob(picture.url.slice(picture.url.indexOf(',') + 1)), (char) =>
        char.charCodeAt(0),
      );
      const saved = await saveAttachment(
        new File([bytes], name, { type: picture.mediaType }),
        thread,
      );
      return { file: { ...saved, name }, preview: picture.url };
    }
  throw new Error(
    cause === undefined
      ? `${name} is not on this thread's host, so it was not attached.`
      : `${name} could not be attached: ${String(cause)}`,
  );
}

/**
 * Whether the file at `path` may be a picture: the host tells a picture by
 * its bytes, so only an extension of another kind of file rules one out.
 */
function mayBePicture(path: string): boolean {
  const mediaType = mediaTypeOf(path);
  return isPicture(mediaType) || mediaType === 'application/octet-stream';
}

/** The file at `path` on `host`, if it is there: a picture as read, any other file by its extension. */
async function lookUp(
  path: string,
  host: string | undefined,
): Promise<{ mediaType: string; url?: string } | undefined> {
  if (mayBePicture(path)) {
    const picture = await readPicture(path, host).catch(() => undefined);
    if (picture) return picture;
  }
  const info = await invoke<{ kind: string }>('classify_path', { path, ...hostArgs(host) });
  return info.kind === 'file' ? { mediaType: mediaTypeOf(path) } : undefined;
}

async function readPicture(path: string, host: string | undefined) {
  const { url } = await invoke<{ url: string }>('read_image', { path, ...hostArgs(host) });
  const mediaType = /^data:([^;,]+)/.exec(url)?.[1];
  if (!mediaType) throw new Error(`${path} did not read as a picture`);
  return { mediaType, url };
}

const hostArgs = (host: string | undefined) => (host ? { cwd: '', host } : { cwd: '' });
