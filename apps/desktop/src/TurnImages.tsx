import { useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { isPicture, pathReference } from './attachmentPreviews';
import { FileHost } from './hooks';
import { ImagePreview } from './ImagePreview';
import type { Attachment, Item } from './types';

/** The most pictures one run of work shows; the rest are its earlier ones. */
export const TURN_IMAGES_SHOWN = 8;

/**
 * The pictures a run of work produced, each once, in the order they came: every picture a
 * tool call keeps as its attachment. That is what `view_image` showed the model and what a
 * shell command made while it ran (`made_images.rs` in core), so a folder the agent only
 * listed shows nothing.
 */
export function turnImages(items: readonly Item[]): Attachment[] {
  const seen = new Set<string>();
  const images: Attachment[] = [];
  for (const item of items) {
    if (item.kind !== 'tool') continue;
    for (const attachment of item.attachments ?? []) {
      if (!isPicture(attachment.mediaType) || seen.has(attachment.path)) continue;
      seen.add(attachment.path);
      images.push(attachment);
    }
  }
  return images;
}

/**
 * The pictures of a run of work as thumbnails under it, shown while the run stays folded, so
 * the user sees what the agent made as it works. Each enlarges like any image in the thread,
 * and paging in its lightbox stays within the run. Only the latest `TURN_IMAGES_SHOWN` show.
 */
export function TurnImages({ items }: { items: readonly Item[] }) {
  const host = useContext(FileHost);
  const images = turnImages(items);
  if (!images.length) return null;
  const shown = images.slice(-TURN_IMAGES_SHOWN);
  const earlier = images.length - shown.length;
  return (
    <div
      className="message-attachments turn-images"
      data-image-gallery=""
      aria-label="Pictures from this work"
    >
      {shown.map((image) => (
        <WhenNear key={image.path}>
          <ImagePreview
            src={pathReference(image.path)}
            alt={image.name}
            name={image.name}
            host={host}
            variant="attachment"
          />
        </WhenNear>
      ))}
      {earlier > 0 && (
        <span className="turn-images-earlier muted">
          {earlier} earlier {earlier === 1 ? 'picture' : 'pictures'} in this work
        </span>
      )}
    </div>
  );
}

/** Elements waiting to come near the viewport, and what each does once it does. */
const waiting = new Map<Element, () => void>();
let observer: IntersectionObserver | undefined;

function observe(element: Element, near: () => void): () => void {
  observer ??= new IntersectionObserver(
    (records) => {
      for (const record of records) {
        if (!record.isIntersecting) continue;
        waiting.get(record.target)?.();
        waiting.delete(record.target);
        observer?.unobserve(record.target);
      }
    },
    // A screen ahead, so a picture is read before it scrolls into view.
    { rootMargin: '100% 0px' },
  );
  waiting.set(element, near);
  observer.observe(element);
  return () => {
    waiting.delete(element);
    observer?.unobserve(element);
  };
}

/**
 * Renders `children` once its place comes near the viewport, and from then on: a picture far
 * up a long history is never read or decoded until it is scrolled to. Where the window cannot
 * tell, it renders at once.
 */
function WhenNear({ children }: { children: ReactNode }) {
  const [near, setNear] = useState(() => typeof IntersectionObserver === 'undefined');
  const place = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const element = place.current;
    if (near || !element) return;
    return observe(element, () => setNear(true));
  }, [near]);
  return near ? children : <span ref={place} className="image-loading turn-image-place" />;
}
