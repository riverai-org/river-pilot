import type { Attachment } from './types';

/** The media types an attachment shows as a picture: those the host's `read_image` reads. */
const PICTURES = new Set(['image/png', 'image/jpeg', 'image/gif', 'image/webp', 'image/svg+xml']);

const LEGACY_IMAGE_TYPES = new Map<string, string>([
  ['image/x-png', 'image/png'],
  ['image/pjpeg', 'image/jpeg'],
  ['image/jpg', 'image/jpeg'],
]);

const EXTENSION_TYPES = new Map<string, string>([
  ['png', 'image/png'],
  ['jpg', 'image/jpeg'],
  ['jpeg', 'image/jpeg'],
  ['gif', 'image/gif'],
  ['webp', 'image/webp'],
  ['svg', 'image/svg+xml'],
  ['pdf', 'application/pdf'],
  ['json', 'application/json'],
  ['csv', 'text/csv'],
  ['txt', 'text/plain'],
  ['md', 'text/markdown'],
  ['log', 'text/plain'],
]);

export function isPicture(mediaType: string): boolean {
  return PICTURES.has(mediaType.toLowerCase());
}

/** The media type a file path's extension says it holds. */
export function mediaTypeOf(path: string): string {
  const extension = /\.([^./\\]+)$/.exec(path)?.[1].toLowerCase();
  return (extension ? EXTENSION_TYPES.get(extension) : undefined) ?? 'application/octet-stream';
}

/**
 * Canonical media type for a dropped, pasted, or picked file. Windows WebView2
 * can report an empty `File.type` (for extensions missing from HKCR, such as
 * `.webp`) or legacy aliases (`image/x-png`, `image/pjpeg`); normalize those
 * and fall back to the filename's extension.
 */
export function attachmentMediaType(file: Pick<File, 'name' | 'type'>): string {
  const raw = file.type.trim().toLowerCase();
  if (raw && raw !== 'application/octet-stream') {
    return LEGACY_IMAGE_TYPES.get(raw) ?? raw;
  }
  const byExtension = mediaTypeOf(file.name);
  return byExtension !== 'application/octet-stream'
    ? byExtension
    : raw || 'application/octet-stream';
}

/** What kind of file an attachment is, in a few letters for its card: its extension, if it has one. */
export function fileKind({ name, mediaType }: Pick<Attachment, 'name' | 'mediaType'>): string {
  const extension = /\.([\p{L}\p{N}]{1,6})$/u.exec(name)?.[1];
  if (extension) return extension.toUpperCase();
  return mediaType.toLowerCase().startsWith('text/') ? 'TEXT' : 'FILE';
}

/** A path as a URI reference, the form an image preview's source takes. */
export function pathReference(path: string): string {
  return path.split('/').map(encodeURIComponent).join('/');
}

/**
 * Pictures attached in this window, as data: URLs read from the files the
 * user gave, by the path the thread's host saved each at. While a picture
 * waits in a composer its thumbnail comes from here, without reading it
 * back from the host, which may be across the network. A sent message reads
 * its pictures from the host like any other. A data: URL is the form every
 * image the window shows takes, so copying and saving work on these too,
 * and one dropped from here stays good wherever it is still shown.
 */
const previews = new Map<string, string>();
/** The most the previews hold, in characters: a few of the largest pictures, dozens of screenshots. */
const MAX_CHARS = 64 * 1024 * 1024;
let held = 0;

/**
 * A path as previews are kept under: a Windows drive-letter or UNC path with
 * `/` for `\`, the form a message's link to it takes, so either finds it.
 */
function previewKey(path: string): string {
  return /^[a-zA-Z]:[\\/]/.test(path) || path.startsWith('\\\\') ? path.replace(/\\/g, '/') : path;
}

/** Keeps `url` as the preview of the attachment saved at `path`, letting go of the oldest past the bound. */
export function keepPreview(path: string, url: string) {
  dropPreview(path);
  path = previewKey(path);
  previews.set(path, url);
  held += url.length;
  for (const [oldest, kept] of previews) {
    if (held <= MAX_CHARS || oldest === path) break;
    previews.delete(oldest);
    held -= kept.length;
  }
}

export function localPreview(path: string): string | undefined {
  return previews.get(previewKey(path));
}

/** Lets go of the preview of the attachment at `path`; a composer still showing it reads it from the host. */
export function dropPreview(path: string) {
  path = previewKey(path);
  const url = previews.get(path);
  if (url === undefined) return;
  previews.delete(path);
  held -= url.length;
}

/** The picture in `file`, as a data: URL. */
export function readPreview(file: Blob, mediaType?: string): Promise<string> {
  const source =
    mediaType && file.type.toLowerCase() !== mediaType.toLowerCase()
      ? file.slice(0, file.size, mediaType)
      : file;
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result as string);
    reader.onerror = () => reject(reader.error ?? new Error('Reading the picture failed'));
    reader.readAsDataURL(source);
  });
}
