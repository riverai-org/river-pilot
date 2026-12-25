import { useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { isVideo, pathReference } from './attachmentPreviews';
import { FileHost } from './hooks';
import type { Attachment, Item } from './types';
import { VideoPreview } from './VideoPreview';

/** The most videos one run of work shows; the rest are its earlier ones. */
export const TURN_IMAGES_SHOWN = 8;

/** Only videos appear below folded work, even for older calls with saved pictures. */
export function turnImages(items: readonly Item[]): Attachment[] {
  return videoAttachments(
    items.flatMap((item) => (item.kind === 'tool' ? (item.attachments ?? []) : [])),
  );
}

function videoAttachments(attachments: readonly Attachment[]): Attachment[] {
  const seen = new Set<string>();
  const images: Attachment[] = [];
  for (const attachment of attachments) {
    if (!isVideo(attachment.mediaType) || seen.has(attachment.path)) continue;
    seen.add(attachment.path);
    images.push(attachment);
  }
  return images;
}

/** The videos of a run of work: its tool calls' when it holds them, else `videos`, as its row names them. */
export function TurnImages({
  items,
  videos,
}: {
  items: readonly Item[];
  videos?: readonly Attachment[];
}) {
  const host = useContext(FileHost);
  const images = items.length || !videos ? turnImages(items) : videoAttachments(videos);
  if (!images.length) return null;
  const shown = images.slice(-TURN_IMAGES_SHOWN);
  const earlier = images.length - shown.length;
  return (
    <div
      className="message-attachments turn-images"
      data-image-gallery=""
      aria-label="Videos from this work"
    >
      {shown.map((image) => (
        <WhenNear key={image.path}>
          <VideoPreview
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
          {earlier} earlier {earlier === 1 ? 'video' : 'videos'} in this work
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
    // A screen ahead, so a video is read before it scrolls into view.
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
 * Renders `children` once its place comes near the viewport, and from then on: a video far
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
