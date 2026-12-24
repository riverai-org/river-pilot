import { useCallback, type RefObject } from 'react';

/** The position kept under `key` for a document the user left, or 0. */
export const keptScroll = (key: string): number => Number(localStorage.getItem(key)) || 0;

export const rememberScroll = (key: string, top: number): void =>
  localStorage.setItem(key, String(top));

/**
 * Returns `scroller` to the position kept under `key`, and keeps it from then
 * on. A document can be hidden, or still short of that position while it
 * renders, so it goes as far as the content reaches and on as that grows,
 * until the user scrolls. Only a position the user chose is kept, never how
 * far a short document let it go. `page_preview.rs` does the same inside a
 * preview frame.
 */
function keepScroll(scroller: HTMLElement, key: string): () => void {
  let target: number | null = keptScroll(key);
  let placed = 0;
  const place = () => {
    if (target === null) return;
    scroller.scrollTop = target;
    placed = scroller.scrollTop;
    if (Math.abs(placed - target) <= 1) target = null;
  };
  const scrolled = () => {
    if (target !== null && Math.abs(scroller.scrollTop - placed) <= 1) return;
    target = null;
    rememberScroll(key, scroller.scrollTop);
  };
  place();
  scroller.addEventListener('scroll', scrolled, { passive: true });
  const observer = new ResizeObserver(place);
  observer.observe(scroller);
  for (const content of scroller.children) observer.observe(content);
  return () => {
    observer.disconnect();
    scroller.removeEventListener('scroll', scrolled);
  };
}

/** A ref for a document's scroller that also sets `scrollerRef` and keeps its position under `key`. */
export function useKeptScroll(scrollerRef: RefObject<HTMLDivElement | null>, key: string) {
  return useCallback(
    (element: HTMLDivElement) => {
      scrollerRef.current = element;
      const stop = keepScroll(element, key);
      return () => {
        stop();
        scrollerRef.current = null;
      };
    },
    [scrollerRef, key],
  );
}
