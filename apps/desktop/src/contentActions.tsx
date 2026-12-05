import { copyImage, copyRichText, copyText } from './clipboard';
import {
  fileName,
  imageExtension,
  imageFile,
  imagePixels,
  type RasterOptions,
} from './imageExport';
import { report } from './report';
import { saveFile } from './saveFile';
import { showToast } from './Toast';

/**
 * Copying and saving what the window shows. Each action confirms with a
 * toast at `anchor`, the element the user acted on, and reports a failure.
 */

export function copyShownText(
  text: string,
  anchor: HTMLElement | null,
  fail: (error: unknown) => void = report,
) {
  void copyText(text).then(() => showToast('Copied', anchor), fail);
}

export function copyShownRichText(
  text: string,
  html: string | undefined,
  anchor: HTMLElement | null,
  fail: (error: unknown) => void = report,
) {
  void (html ? copyRichText(text, html) : copyText(text)).then(
    () => showToast('Copied', anchor),
    fail,
  );
}

/** Resolves after the next frame has painted, so feedback shows before heavy work. */
function painted() {
  return new Promise<void>((done) => requestAnimationFrame(() => setTimeout(done)));
}

/** Copies an image as pixels; a large one takes a moment to draw, so it says so first. */
export function copyShownImage(url: string, anchor: HTMLElement | null, options?: RasterOptions) {
  showToast('Copying…', anchor);
  void painted()
    .then(() => imagePixels(url, options))
    .then(copyImage)
    .then(() => showToast('Copied', anchor), report);
}

/** Saves the image at `url` as its own file type, named after `name`. */
export function saveShownImage(url: string, name: string, anchor: HTMLElement | null) {
  void (async () => {
    const file = await imageFile(url);
    return saveFile(fileName(name, imageExtension(file.type)), file.bytes);
  })().then((saved) => saved && showToast('Saved', anchor), report);
}

/** Saves content the window made, such as a PNG it draws or a CSV it writes. */
export function saveShown(
  name: string,
  content: string | Uint8Array | (() => Promise<Uint8Array>),
  anchor: HTMLElement | null,
) {
  void (async () =>
    saveFile(name, typeof content === 'function' ? await content() : content))().then(
    (saved) => saved && showToast('Saved', anchor),
    report,
  );
}

export function CopyIcon({ size = 14 }: { size?: number }) {
  return (
    <svg
      viewBox="0 0 16 16"
      width={size}
      height={size}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.3"
      aria-hidden="true"
    >
      <rect x="5.5" y="5.5" width="8" height="8" rx="1.5" />
      <path d="M10.5 5.5v-2a1 1 0 0 0-1-1h-6a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2" />
    </svg>
  );
}

export function SaveIcon({ size = 14 }: { size?: number }) {
  return (
    <svg
      viewBox="0 0 16 16"
      width={size}
      height={size}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.3"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M8 2.5v8M4.5 7 8 10.5 11.5 7M3 13.5h10" />
    </svg>
  );
}
