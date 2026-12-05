import { useLayoutEffect, useState, type CSSProperties, type ReactNode } from 'react';
import { createPortal } from 'react-dom';

/**
 * Whether `mark` is drawn. An older webview (macOS 14.0's) cannot say, so there a mark with
 * no box of its own, or under an ancestor with none, is the one that is not.
 */
function onScreen(mark: HTMLElement): boolean {
  if (mark.checkVisibility) return mark.checkVisibility();
  for (let part: Element | null = mark; part; part = part.parentElement)
    if (getComputedStyle(part).display === 'none') return false;
  return true;
}

/** The hint's width, as `.chief-hint` sets it. */
const HINT_WIDTH = 280;
/** The side of the caret's square, as `.chief-hint::before` sets it. */
const CARET = 12.8;

/**
 * The one-time hint under the Chief of Staff's mark. It is drawn over the
 * window, not inside the sidebar, so the sidebar's edge never cuts it off.
 */
export function ChiefHint({
  anchor,
  centred = false,
  children,
}: {
  /** The mark the hint points at. */
  anchor: HTMLElement | null;
  /**
   * A hint with no mark of its own, under a small control such as a button: the caret points
   * at the control's middle and the text has the card's width.
   */
  centred?: boolean;
  children: ReactNode;
}) {
  const [place, setPlace] = useState<{ top: number; left: number; caret: number }>();
  useLayoutEffect(() => {
    if (!anchor) return;
    const measure = () => {
      const box = anchor.getBoundingClientRect();
      // A mark that is not on screen, as when its pane is put away, has nothing to point at.
      if (!onScreen(anchor)) {
        setPlace(undefined);
        return;
      }
      // Under the icon, kept inside the window: a sidebar on the right puts the icon near its
      // edge. The caret still points at the icon.
      if (centred) {
        // The caret's middle goes under the mark's. Under a mark near the window's edge the
        // card keeps a little off the edge, and the caret, a narrow one, sits where the card's
        // corner has all but finished turning.
        const middle = box.left + box.width / 2;
        const left = Math.max(8, Math.min(middle - 36, innerWidth - HINT_WIDTH - 3));
        const caret = Math.max(14, Math.min(middle - left, HINT_WIDTH - 14)) - CARET / 2;
        setPlace({ top: box.bottom + 10, left, caret });
        return;
      }
      const left = Math.max(8, Math.min(box.left, innerWidth - HINT_WIDTH - 8));
      setPlace({ top: box.bottom + 10, left, caret: box.left - left + 21.5 - CARET / 2 });
    };
    measure();
    const watcher = new ResizeObserver(measure);
    watcher.observe(anchor);
    window.addEventListener('resize', measure);
    return () => {
      watcher.disconnect();
      window.removeEventListener('resize', measure);
    };
  }, [anchor, centred]);
  if (!anchor || !place) return null;
  return createPortal(
    <div
      className={centred ? 'chief-hint plain' : 'chief-hint'}
      role="status"
      style={{ top: place.top, left: place.left, '--caret': `${place.caret}px` } as CSSProperties}
    >
      {children}
    </div>,
    document.body,
  );
}
