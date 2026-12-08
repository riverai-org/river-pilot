import { invoke } from '@tauri-apps/api/core';
import { fileArgs } from './hosts';

/** An image as a data: URL, and the path it was read from on its host. */
export interface ReadImage {
  url: string;
  path?: string;
}

/** What `read_image` answers: the image, or `unchanged` when the caller's `known` etag still holds. */
interface Reply {
  url?: string;
  path?: string;
  etag?: string;
  unchanged?: boolean;
}

interface Held extends ReadImage {
  etag?: string;
}

/** The most image data the window holds: the oldest read goes first past it. */
const HELD_CHARS = 32 * 1024 * 1024;
const held = new Map<string, Held>();
let heldChars = 0;
const reading = new Map<string, Promise<ReadImage>>();

function imageKey(path: string, cwd: string, host: string | null) {
  return `${host ?? ''}\0${cwd}\0${path}`;
}

function hold(key: string, image: Held) {
  const previous = held.get(key);
  if (previous) heldChars -= previous.url.length;
  held.delete(key);
  if (image.url.length > HELD_CHARS) return;
  held.set(key, image);
  heldChars += image.url.length;
  for (const [oldest, { url }] of held) {
    if (heldChars <= HELD_CHARS) break;
    held.delete(oldest);
    heldChars -= url.length;
  }
}

/** The image this window last read from `path`, shown while it is read again. */
export function heldImage(path: string, cwd: string, host: string | null): ReadImage | undefined {
  return held.get(imageKey(path, cwd, host));
}

/**
 * Reads the image at `path` on `host`. An image the window holds is asked
 * after by its etag, and its host sends it again only when it changed. Reads
 * of one image at once share one call.
 */
export function readImage(path: string, cwd: string, host: string | null): Promise<ReadImage> {
  const key = imageKey(path, cwd, host);
  const running = reading.get(key);
  if (running) return running;
  const known = held.get(key);
  const read = invoke<Reply>('read_image', {
    path,
    ...fileArgs(cwd, host === null ? null : { host }),
    ...(known?.etag ? { known: known.etag } : {}),
  })
    .then((reply) => {
      if (reply.unchanged && known) {
        hold(key, known);
        return { url: known.url, path: reply.path ?? known.path };
      }
      if (typeof reply.url !== 'string')
        throw new Error(`read_image for ${path} on ${host ?? 'this machine'} returned no image`);
      hold(key, { url: reply.url, path: reply.path, etag: reply.etag });
      return { url: reply.url, path: reply.path };
    })
    .finally(() => reading.delete(key));
  reading.set(key, read);
  return read;
}

/** Forgets every image the window holds (for tests). */
export function clearHeldImages() {
  held.clear();
  heldChars = 0;
  reading.clear();
}
