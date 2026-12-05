/**
 * Moves a fixed-position element `gap` px above `anchor`, centered on it, or below when there is
 * no room above, kept 8px inside the window. Returns which side of `anchor` it landed on.
 */
export function placeAboveWithSide(
  element: HTMLElement,
  anchor: DOMRect,
  gap = 8,
): 'above' | 'below' {
  const bounds = element.getBoundingClientRect();
  const left = Math.max(
    8,
    Math.min((anchor.left + anchor.right - bounds.width) / 2, window.innerWidth - bounds.width - 8),
  );
  const above = anchor.top - bounds.height - gap;
  const fitsAbove = above >= 8;
  const top = Math.max(
    8,
    Math.min(fitsAbove ? above : anchor.bottom + gap, window.innerHeight - bounds.height - 8),
  );
  element.style.left = `${left}px`;
  element.style.top = `${top}px`;
  return fitsAbove ? 'above' : 'below';
}

/**
 * Moves a fixed-position element 8px above `anchor`, centered on it, or below when there is no
 * room above, kept 8px inside the window.
 */
export function placeAbove(element: HTMLElement, anchor: DOMRect) {
  placeAboveWithSide(element, anchor, 8);
}

/** Which side of its anchor `placeBeside` put a popover on; `center` when it had none. */
export type Side = 'right' | 'below' | 'above' | 'center';

/**
 * Where a popover `size` big goes beside `anchor` in a `view`-sized window: to its right,
 * centered on it, else below it, else above it, 8px from it and kept 8px inside the window;
 * with no anchor, in the middle of the window. `caret` is how far along the popover's near
 * edge the anchor's middle is, for a pointer drawn there.
 */
export function placeBeside(
  size: { width: number; height: number },
  anchor: DOMRect | undefined,
  view: { width: number; height: number },
): { left: number; top: number; side: Side; caret: number } {
  const clamp = (value: number, room: number) => Math.max(8, Math.min(value, room - 8));
  if (!anchor) {
    return {
      left: clamp((view.width - size.width) / 2, view.width - size.width),
      top: clamp((view.height - size.height) / 2, view.height - size.height),
      side: 'center',
      caret: 0,
    };
  }
  const middleY = (anchor.top + anchor.bottom) / 2;
  const middleX = (anchor.left + anchor.right) / 2;
  // The pointer stays clear of the popover's rounded corners.
  const along = (offset: number, length: number) => Math.max(16, Math.min(offset, length - 16));
  if (anchor.right + 8 + size.width <= view.width - 8) {
    const top = clamp(middleY - size.height / 2, view.height - size.height);
    return {
      left: anchor.right + 8,
      top,
      side: 'right',
      caret: along(middleY - top, size.height),
    };
  }
  const left = clamp(middleX - size.width / 2, view.width - size.width);
  const caret = along(middleX - left, size.width);
  if (anchor.bottom + 8 + size.height <= view.height - 8)
    return { left, top: anchor.bottom + 8, side: 'below', caret };
  return {
    left,
    top: clamp(anchor.top - 8 - size.height, view.height - size.height),
    side: 'above',
    caret,
  };
}
