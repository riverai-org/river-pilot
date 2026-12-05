import type { Pixels } from './clipboard';

/** The file extension of each image type River Pilot shows. */
const EXTENSIONS: Record<string, string> = {
  'image/png': 'png',
  'image/jpeg': 'jpg',
  'image/gif': 'gif',
  'image/webp': 'webp',
  'image/svg+xml': 'svg',
};

/** WebKit's limit on a canvas's area, in pixels. */
const MAX_PIXELS = 16_777_216;

export interface ImageFile {
  bytes: Uint8Array;
  type: string;
}

const DATA_URL = /^data:([^;,]+)((?:;[^;,]*)*),/;

/** The type of an image the window shows, read from its data: URL without decoding it. */
export function imageType(url: string): string {
  const type = DATA_URL.exec(url)?.[1];
  if (!type) throw new Error('Only an image the window has loaded can be copied or saved');
  return type.toLowerCase();
}

/** `Uint8Array.fromBase64`, which WebKit implements natively; TypeScript's ES2023 lib omits it. */
type Base64Decoder = { fromBase64?: (text: string) => Uint8Array };

/** Base64 characters the fallback decodes between yields: a few milliseconds of work. */
const CHUNK = 1 << 20;

/**
 * The bytes `text` encodes. WebKit's native decoder takes milliseconds even
 * for a 20 MiB image; without it, decoding goes a chunk at a time and yields
 * between chunks, so the window keeps answering input.
 */
async function base64Bytes(text: string): Promise<Uint8Array> {
  const native = (Uint8Array as Base64Decoder).fromBase64;
  if (native) return native(text);
  const clean = text.replace(/=+$/, '');
  const bytes = new Uint8Array(Math.floor((clean.length * 3) / 4));
  let written = 0;
  for (let start = 0; start < clean.length; start += CHUNK) {
    if (start) await new Promise((done) => setTimeout(done));
    // CHUNK is a multiple of 4, so every chunk but the last decodes whole.
    const binary = atob(clean.slice(start, start + CHUNK));
    for (let i = 0; i < binary.length; i++) bytes[written++] = binary.charCodeAt(i);
  }
  return bytes.subarray(0, written);
}

/** The file behind an image the window shows. Every image it shows is a data: URL. */
export async function imageFile(url: string): Promise<ImageFile> {
  const type = imageType(url);
  const [header, , parameters] = DATA_URL.exec(url)!;
  const data = url.slice(header.length);
  const bytes = parameters.split(';').includes('base64')
    ? await base64Bytes(data)
    : new TextEncoder().encode(decodeURIComponent(data));
  return { bytes, type };
}

/**
 * A file name for content called `name`, ending in `extension`: `name` keeps
 * an extension it already has, and loses characters file systems refuse.
 */
export function fileName(name: string, extension: string): string {
  const base = name
    .replace(/[\\/:*?"<>|]+/g, '-')
    .replace(/\p{Cc}+/gu, '-')
    .replace(/\s+/g, ' ')
    .trim()
    .replace(/^\.+/, '')
    .slice(0, 120);
  if (!base) return `image.${extension}`;
  const ending = /\.([a-z0-9]+)$/i.exec(base)?.[1].toLowerCase();
  if (ending === extension || (extension === 'jpg' && ending === 'jpeg')) return base;
  return `${base}.${extension}`;
}

/** The extension for an image type, `png` for one River Pilot does not know. */
export function imageExtension(type: string): string {
  return EXTENSIONS[type] ?? 'png';
}

/** CSS pixels per absolute length unit an SVG may size itself in. */
const UNIT_PIXELS: Record<string, number> = {
  '': 1,
  px: 1,
  in: 96,
  cm: 96 / 2.54,
  mm: 96 / 25.4,
  q: 96 / 101.6,
  pt: 96 / 72,
  pc: 16,
};

/** An SVG length in CSS pixels; `undefined` for a relative one (%, em) or none. */
function svgLength(value: string | null): number | undefined {
  const match = /^\s*([+]?\d*\.?\d+(?:e[+-]?\d+)?)\s*([a-z]*)\s*$/i.exec(value ?? '');
  const scale = match && UNIT_PIXELS[match[2].toLowerCase()];
  const length = match && scale ? Number(match[1]) * scale : undefined;
  return length && length > 0 ? length : undefined;
}

/**
 * An SVG document's own size in CSS pixels: its width and height in absolute
 * units, or else its viewBox, scaled to the one absolute side it names.
 */
export function svgSize(svg: string): { width: number; height: number } | undefined {
  const root = new DOMParser().parseFromString(svg, 'image/svg+xml').documentElement;
  const width = svgLength(root.getAttribute('width'));
  const height = svgLength(root.getAttribute('height'));
  if (width && height) return { width, height };
  const box = root
    .getAttribute('viewBox')
    ?.trim()
    .split(/[\s,]+/)
    .map(Number);
  if (!(box?.length === 4 && box[2] > 0 && box[3] > 0)) return undefined;
  const ratio = box[3] / box[2];
  if (width) return { width, height: width * ratio };
  if (height) return { width: height / ratio, height };
  return { width: box[2], height: box[3] };
}

export interface RasterOptions {
  /** A color drawn under the image, for a diagram drawn for the page behind it. */
  background?: string;
}

/**
 * The image at `url` drawn on a canvas: a bitmap at its own size, an SVG at
 * twice its size so it stays sharp where it is pasted. Never larger than a
 * canvas may be.
 */
async function draw(url: string, { background }: RasterOptions): Promise<HTMLCanvasElement> {
  const vector = imageType(url) === 'image/svg+xml';
  const image = new Image();
  image.src = url;
  await image.decode();
  // An SVG is small; a bitmap's own size comes from decoding it, not its bytes.
  const own = vector ? svgSize(new TextDecoder().decode((await imageFile(url)).bytes)) : undefined;
  const width = own?.width ?? image.naturalWidth;
  const height = own?.height ?? image.naturalHeight;
  if (!(width > 0 && height > 0)) throw new Error('The image has no size to copy');
  const scale = Math.min(vector ? 2 : 1, Math.sqrt(MAX_PIXELS / (width * height)));
  const canvas = document.createElement('canvas');
  canvas.width = Math.max(1, Math.round(width * scale));
  canvas.height = Math.max(1, Math.round(height * scale));
  const context = canvas.getContext('2d');
  if (!context) throw new Error('Could not draw the image to copy it');
  if (background) {
    context.fillStyle = background;
    context.fillRect(0, 0, canvas.width, canvas.height);
  }
  context.drawImage(image, 0, 0, canvas.width, canvas.height);
  return canvas;
}

/** The pixels of the image at `url`, for the clipboard. */
export async function imagePixels(url: string, options: RasterOptions = {}): Promise<Pixels> {
  const canvas = await draw(url, options);
  const data = canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height);
  return {
    rgba: new Uint8Array(data.data.buffer, data.data.byteOffset, data.data.byteLength),
    width: data.width,
    height: data.height,
  };
}

/** The image at `url` as a PNG file. */
export async function imagePng(url: string, options: RasterOptions = {}): Promise<Uint8Array> {
  const canvas = await draw(url, options);
  const blob = await new Promise<Blob | null>((done) => canvas.toBlob(done, 'image/png'));
  if (!blob) throw new Error('Could not encode the image as PNG');
  return new Uint8Array(await blob.arrayBuffer());
}
