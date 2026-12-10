import { invoke } from '@tauri-apps/api/core';
import { revealItemInDir } from '@tauri-apps/plugin-opener';
import {
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type CSSProperties,
  type ReactNode,
  type RefObject,
} from 'react';
import { ActionMenu, atPointer, type MenuAction, type MenuPlace } from './ActionMenu';
import { chordLabel, isWindows } from './keys';
import {
  copyShownImage,
  copyShownText,
  CopyIcon,
  saveShownImage,
  SaveIcon,
} from './contentActions';
import { fileReference } from './fileReference';
import { Files } from './hooks';
import { hostLabel } from './hosts';
import { copyLinkUrl, isExternalBrowserClick, openLinkDefaultBrowser } from './linkActions';
import { ExternalBrowserIcon } from './LinkHoverBar';
import { report } from './report';
import { usePeerRead } from './usePeerRead';
import { documentBasename, isLocalAbsolutePath } from './workspace';
import { ZoomLightbox } from './ZoomLightbox';

/**
 * File names of the raster image types "Open file" is offered for. The host
 * decides what is opened (`files::open_image`): it refuses `.svg` externally so
 * a browser never executes embedded scripts (inline previews still support
 * SVG), and refuses any path that does not lead to a raster image named as one.
 */
const IMAGE_FILE = /\.(?:png|jpe?g|gif|webp)$/i;

/** What an enlarged image shows, and what its lightbox offers for it. */
interface Enlargeable {
  url: string;
  alt: string;
  /** Opens the image's file in the app the system opens its type with. */
  openFile?: () => void;
  /** Copies the image, confirming at `anchor`. */
  copy(anchor: HTMLElement | null): void;
  /** Saves the image, confirming at `anchor`. */
  save(anchor: HTMLElement | null): void;
}

interface NaturalSize {
  width: number;
  height: number;
}

/**
 * The natural size of each image shown, by where it was read from. A preview that mounts again
 * sizes its frame from this in its first render, while the image is still being read.
 */
const naturalSizes = new Map<string, NaturalSize>();
const NATURAL_SIZES_KEPT = 2000;

function rememberNaturalSize(key: string, size: NaturalSize) {
  naturalSizes.delete(key);
  naturalSizes.set(key, size);
  // The oldest goes first: a Map lists its keys in the order they were set.
  for (const oldest of naturalSizes.keys()) {
    if (naturalSizes.size <= NATURAL_SIZES_KEPT) break;
    naturalSizes.delete(oldest);
  }
}

/** Each preview with an image to enlarge, by its element: its image as of its latest render. */
const enlargeable = new WeakMap<Element, RefObject<Enlargeable | undefined>>();
/** Counts the previews that came and went, so an open lightbox can follow its series. */
let previewsVersion = 0;
const previewListeners = new Set<() => void>();

/** Copy image: on a preview, or in the lightbox. */
function copyClicked(copy: (anchor: HTMLElement) => void, anchor: HTMLElement) {
  copy(anchor);
}

/** Save image: on a preview, or in the lightbox. */
function saveClicked(save: (anchor: HTMLElement) => void, anchor: HTMLElement) {
  save(anchor);
}

function previewsChanged() {
  previewsVersion += 1;
  for (const listener of previewListeners) listener();
}

function subscribePreviews(listener: () => void) {
  previewListeners.add(listener);
  return () => void previewListeners.delete(listener);
}

/**
 * The previews with an image to enlarge in the series of `opener`, in the
 * order they appear: those owned directly by its nearest `data-image-gallery`
 * element, such as a thread's transcript or a workspace tab, excluding
 * previews inside nested `data-image-gallery` sub-galleries (such as a work
 * run's picture strip). A preview outside any is a series of one.
 */
function seriesOf(opener: Element): Element[] {
  const gallery = opener.closest('[data-image-gallery]');
  return gallery
    ? [...gallery.querySelectorAll('.image-preview')].filter(
        (preview) =>
          enlargeable.has(preview) && preview.closest('[data-image-gallery]') === gallery,
      )
    : [opener];
}

/** `src` when it is an image to show as it is, rather than a file to read. */
function imageUrl(src: string) {
  return /^https?:\/\//i.test(src) || /^data:image\/(png|jpeg|gif|webp|svg\+xml);base64,/i.test(src)
    ? src
    : undefined;
}

export function ImagePreview({
  src,
  alt,
  name,
  cwd,
  host,
  linkHref,
  onOpenLink,
  variant = 'inline',
  fallback,
}: {
  src: string;
  alt: string;
  /** The file's name, when its path has none worth showing or saving under. */
  name?: string;
  cwd?: string;
  /** The host the image is on; `null` for this machine. */
  host: string | null;
  /** Outer Markdown link destination when the image is wrapped in `[![alt](src)](href)`. */
  linkHref?: string;
  /** Opens `linkHref` when activated from the image badge or menu. */
  onOpenLink?(href: string, options?: { externalBrowser?: boolean }): void;
  /** `attachment` is a thumbnail its container sizes, as in a message's attachments. */
  variant?: 'inline' | 'document' | 'attachment';
  /** Shown in place of an image that cannot be read or decoded, such as a card for its file. */
  fallback?: ReactNode;
}) {
  const [broken, setBroken] = useState<string>();
  const [measured, setMeasured] = useState<NaturalSize & { url: string }>();
  const [enlarged, setEnlarged] = useState(false);
  const [menu, setMenu] = useState<MenuPlace>();
  const preview = useRef<HTMLSpanElement>(null);
  const files = useContext(Files);
  const path = fileReference(src)?.path;
  const file = name ?? (path ? documentBasename(path, cwd ?? '') : undefined);
  // A file on another host has no app on this machine to open it with.
  const openFile =
    files.local && host === null && path && IMAGE_FILE.test(path)
      ? () =>
          void invoke('open_image_file', { path, cwd: cwd ?? '' }).catch((error: unknown) =>
            report(error),
          )
      : undefined;
  const named = [alt || 'Image', file && file !== alt && `(${file})`].filter(Boolean).join(' ');
  const load = useCallback(async () => {
    const reference = fileReference(src);
    if (reference) {
      const home = reference.path.startsWith('~/') || reference.path.startsWith('~\\');
      if (!cwd && !isLocalAbsolutePath(reference.path) && !home)
        throw new Error(`No workspace is available to resolve ${reference.path}`);
      return files.readImage(reference.path, cwd ?? '', host);
    }
    const url = imageUrl(src);
    if (url) return { url };
    throw new Error(`Unsupported image source: ${src}`);
  }, [src, cwd, host, files]);
  const image = usePeerRead(host, load);
  // An image the window still holds shows while it is read again, and while its host is away.
  const held =
    image.value === undefined && image.error !== 'failed' && path !== undefined
      ? files.heldImage?.(path, cwd ?? '', host)
      : undefined;
  const read = image.value ?? held;
  // An image already in hand shows in the first frame, not after a read.
  const url = imageUrl(src) ?? read?.url;
  const error =
    (held ? undefined : image.error) ??
    (url !== undefined && broken === url ? 'failed' : undefined);
  // An image written into the text is its own source: too long to keep as a key.
  const sizeKey = /^data:/i.test(src) ? undefined : `${host ?? ''}\n${cwd ?? ''}\n${src}`;
  const natural =
    measured && measured.url === url ? measured : sizeKey ? naturalSizes.get(sizeKey) : undefined;
  // An image of known size takes its own height in the frame, loading or shown, so a wide one
  // leaves no band beneath it.
  const sized = error ? undefined : natural;
  // The file the image was read from, on this machine; a peer's path names a file elsewhere.
  const localPath = files.local && host === null ? read?.path : undefined;
  const saveName = file || alt || 'image';
  const copy = (anchor: HTMLElement | null) => url && copyShownImage(url, anchor);
  const save = (anchor: HTMLElement | null) => url && saveShownImage(url, saveName, anchor);
  const shown: Enlargeable | undefined =
    url && !error ? { url, alt, openFile, copy, save } : undefined;
  const latest = useRef(shown);
  useLayoutEffect(() => {
    latest.current = shown;
  });
  const showable = shown !== undefined;
  useLayoutEffect(() => {
    const element = preview.current;
    if (!element || !showable) return;
    enlargeable.set(element, latest);
    previewsChanged();
    return () => {
      enlargeable.delete(element);
      previewsChanged();
    };
  }, [showable]);
  const actions: MenuAction[] = [
    ...(linkHref
      ? [
          {
            label: 'Open link',
            run: () => (onOpenLink ? onOpenLink(linkHref) : void openLinkDefaultBrowser(linkHref)),
          },
          {
            label: 'Copy link URL',
            run: () => void copyLinkUrl(linkHref, preview.current),
          },
        ]
      : []),
    {
      label: 'Copy image',
      run: () => copy(preview.current),
      ...(linkHref ? { separator: true } : {}),
    },
    { label: 'Save image as…', run: () => save(preview.current) },
    ...(localPath
      ? [
          {
            label: 'Copy path',
            run: () => copyShownText(localPath, preview.current),
            separator: true,
          },
          {
            label: isWindows() ? 'Reveal in File Explorer' : 'Reveal in Finder',
            run: () => void revealItemInDir(localPath).catch((error: unknown) => report(error)),
          },
          ...(openFile ? [{ label: 'Open in default app', run: openFile }] : []),
        ]
      : []),
  ];
  // Its reads go on: a host that comes back brings the image back.
  if (error && fallback) return fallback;
  const thumbnail = variant === 'attachment';
  return (
    <span ref={preview} className={`image-preview image-preview-${variant}`}>
      <span
        className="image-frame"
        data-sized={sized ? '' : undefined}
        style={
          sized &&
          ({ '--image-width': sized.width, '--image-height': sized.height } as CSSProperties)
        }
      >
        {error ? (
          <button
            type="button"
            className="image-error"
            title="Try again"
            onClick={(event) => {
              event.preventDefault();
              event.stopPropagation();
              setBroken(undefined);
              image.retry();
            }}
          >
            {error === 'offline'
              ? `${named} unavailable: ${(host && hostLabel(host)) || 'its host'} is offline; retrying`
              : `Could not display ${named}. Click to try again.`}
          </button>
        ) : url ? (
          <span
            className="image-shot"
            onContextMenu={(event) => {
              event.preventDefault();
              event.stopPropagation();
              setMenu(atPointer(event, event.currentTarget));
            }}
          >
            <button
              type="button"
              className="image-thumbnail"
              aria-label={`Enlarge ${alt || 'image'}`}
              title={thumbnail ? named : 'Click to enlarge'}
              onClick={(event) => {
                event.preventDefault();
                event.stopPropagation();
                setEnlarged(true);
              }}
            >
              <img
                src={url}
                alt={alt}
                onLoad={({ currentTarget: { naturalWidth: width, naturalHeight: height } }) => {
                  // An image with no size of its own, as some SVGs, keeps the whole frame.
                  if (!width || !height) return;
                  // Kept for this image even when it is the remembered size: what another
                  // preview reads at the same place later is not what this one shows.
                  if (
                    measured?.url !== url ||
                    measured.width !== width ||
                    measured.height !== height
                  )
                    setMeasured({ url, width, height });
                  if (sizeKey) rememberNaturalSize(sizeKey, { width, height });
                }}
                onError={() => {
                  console.debug('decoding an image', src);
                  setBroken(url);
                }}
              />
            </button>
            <span className="image-actions">
              {linkHref && (
                <button
                  type="button"
                  aria-label="Open link"
                  title={linkHref}
                  onClick={(event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    if (onOpenLink) {
                      onOpenLink(linkHref, {
                        externalBrowser: isExternalBrowserClick(event.nativeEvent),
                      });
                    } else {
                      void openLinkDefaultBrowser(linkHref);
                    }
                  }}
                >
                  <ExternalBrowserIcon />
                </button>
              )}
              <button
                type="button"
                aria-label="Copy image"
                title="Copy image"
                onClick={(event) => {
                  event.preventDefault();
                  event.stopPropagation();
                  copyClicked(copy, event.currentTarget);
                }}
              >
                <CopyIcon />
              </button>
              <button
                type="button"
                aria-label="Save image"
                title="Save image…"
                onClick={(event) => {
                  event.preventDefault();
                  event.stopPropagation();
                  saveClicked(save, event.currentTarget);
                }}
              >
                <SaveIcon />
              </button>
            </span>
          </span>
        ) : thumbnail ? (
          <span className="image-loading" role="status" aria-label={`Loading ${alt || 'image'}`} />
        ) : (
          <span className="muted" role="status">
            Loading {alt || 'image'}…
          </span>
        )}
      </span>
      {menu && url && !error && (
        <ActionMenu
          at={menu}
          label="Image actions"
          actions={actions}
          close={() => setMenu(undefined)}
        />
      )}
      {enlarged && shown && (
        <ImageLightbox opened={shown} anchor={preview} close={() => setEnlarged(false)} />
      )}
    </span>
  );
}

/**
 * The enlarged image of the preview at `anchor`, which zooms and pans. The
 * arrow keys and the header's arrows step through the other images of its
 * series in the same lightbox, like a chat app's media viewer; each starts
 * fitted.
 */
function ImageLightbox({
  opened,
  anchor,
  close,
}: {
  /** The image of the preview it opened from. */
  opened: Enlargeable;
  anchor: RefObject<Element | null>;
  close(): void;
}) {
  // Renders again as previews come and go, so the count and arrows stay current.
  useSyncExternalStore(subscribePreviews, () => previewsVersion);
  const opener = anchor.current!;
  const [{ preview, steps }, setShown] = useState({ preview: opener, steps: 0 });
  const copyButton = useRef<HTMLButtonElement>(null);
  const series = seriesOf(opener);
  const index = series.indexOf(preview);
  const image = preview === opener ? opened : enlargeable.get(preview)?.current;
  // The image shown left the page or failed: close, as when the opener goes.
  const gone = index < 0 || !image;
  useEffect(() => {
    if (gone) close();
  }, [gone, close]);
  if (!image) return null;
  const { url, alt, openFile, copy, save } = image;
  const count = series.length;
  const step = (by: -1 | 1) => {
    const next = series[index + by];
    if (!next) return;
    setShown({ preview: next, steps: steps + 1 });
  };
  return (
    <ZoomLightbox
      className="image-lightbox"
      label={alt || 'Image preview'}
      closeLabel="Close image preview"
      anchor={anchor}
      src={url}
      imageKey={steps}
      fitLimit={1}
      alt={alt || 'Image'}
      close={close}
      copy={() => copy(copyButton.current)}
      step={count > 1 ? step : undefined}
      actions={
        <>
          {count > 1 && (
            <div className="lightbox-steps" role="group" aria-label="Browse images">
              <button
                type="button"
                aria-label="Previous image"
                title="Previous image (←)"
                disabled={index <= 0}
                onClick={() => {
                  step(-1);
                }}
              >
                ‹
              </button>
              <output>
                {index + 1} of {count}
              </output>
              <button
                type="button"
                aria-label="Next image"
                title="Next image (→)"
                disabled={index === count - 1}
                onClick={() => {
                  step(1);
                }}
              >
                ›
              </button>
            </div>
          )}
          <button
            ref={copyButton}
            type="button"
            className="lightbox-action"
            title={`Copy image (${chordLabel('cmd+c')})`}
            onClick={(event) => copyClicked(copy, event.currentTarget)}
          >
            <CopyIcon size={13} />
            Copy
          </button>
          <button
            type="button"
            className="lightbox-action"
            title="Save image"
            onClick={(event) => saveClicked(save, event.currentTarget)}
          >
            <SaveIcon size={13} />
            Save…
          </button>
          {openFile && (
            <button
              type="button"
              title="Open in its default app"
              onClick={() => {
                openFile();
              }}
            >
              Open file
            </button>
          )}
        </>
      }
    />
  );
}
