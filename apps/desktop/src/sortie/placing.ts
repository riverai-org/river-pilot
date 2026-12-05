/**
 * Where the display's foreground pieces stand: the small picture that turns the pane to the
 * display, and the prompt beside the figure's middle. The figure itself is drawn over the whole
 * conversation, but these belong to one thread pane, the focused one of a split, and keep inside
 * its sides: the picture is where that pane's text is set small (which the pane clips), and the
 * prompt is not to lie over the other pane's text. All of it is in the canvas's own measure,
 * from the conversation's left edge.
 */

/** The small picture's width, and the least it is drawn at. */
export const PEEK_WIDE = 150;
export const PEEK_LEAST = 96;
/** The least width the prompt is written at beside the figure's middle. */
const PROMPT_LEAST = 160;

/** A pane's sides. */
export interface Sides {
  left: number;
  right: number;
}

/**
 * The small picture's box: at the head of the pane's right margin, as wide as that margin
 * allows. None where the margin is too narrow for it, or the pane too short.
 */
export function peekPlace(own: Sides, textRight: number | undefined, top: number, foot: number) {
  const margin = textRight === undefined ? (own.right - own.left) / 2 : own.right - textRight;
  const wide = Math.min(Math.round(Math.max(0, margin)) - 28, PEEK_WIDE);
  const tall = Math.round(wide * 0.6);
  if (wide < PEEK_LEAST || top + tall >= foot) return undefined;
  return { left: own.right - 14 - wide, top, wide, tall };
}

/**
 * How wide the prompt may be written beside the figure's middle at `hub`, ending short of
 * `until` (the pane's right side, or the small picture). Nothing where the middle is not over
 * the pane, or there is too little of the pane to its right: the prompt then heads the pane.
 */
export function promptBeside(hub: number, own: Sides, until: number, most: number) {
  if (hub < own.left + 8 || hub > own.right) return undefined;
  const room = Math.min(until, own.right) - hub - 32;
  return room < PROMPT_LEAST ? undefined : Math.min(most, room);
}

/** A box: its corner and its size. */
export interface Box {
  left: number;
  top: number;
  width: number;
  height: number;
}

/**
 * How the text is set small in the small picture's box: the scale, the move and the cut that
 * put the foot of the column that is read into the box, under the box's label. `transcript` is
 * what is scaled, where it lies before it is (in a split it starts under the pane's own header,
 * not at the pane's corner), and the move and the cut are from its own corner, as a transform
 * and a clip of it are.
 */
export function chatSmall(
  box: { left: number; top: number; wide: number; tall: number },
  transcript: Box,
  column: { left: number; width: number },
  foot: number,
) {
  const k = (box.wide - 12) / column.width;
  // Within the transcript: where the column starts, where the text ends, and from where it shows.
  const start = column.left - transcript.left;
  const end = foot - transcript.top;
  const from = Math.max(0, end - (box.tall - 24) / k);
  return {
    k,
    x: box.left + 6 - transcript.left - start * k,
    y: box.top + 19 - transcript.top - from * k,
    clip: [
      from,
      Math.max(0, transcript.width - start - column.width),
      Math.max(0, transcript.height - end),
      Math.max(0, start),
    ] as const,
  };
}

/**
 * Where `el` lies within `within` as the page laid it out, whatever has been done to it or to
 * anything round it since by a transform: from the layout's own offsets, less how far what holds
 * it has been scrolled. Nothing where `within` is not what `el` is laid out against.
 */
export function laidOut(el: HTMLElement, within: HTMLElement): Box | undefined {
  let left = 0;
  let top = 0;
  let at: HTMLElement | null = el;
  while (at && at !== within) {
    left += at.offsetLeft;
    top += at.offsetTop;
    const against = at.offsetParent as HTMLElement | null;
    // Everything between it and what it is laid out against may be scrolled, that included.
    for (
      let held: HTMLElement | null = at.parentElement;
      held && held !== within;
      held = held.parentElement
    ) {
      left -= held.scrollLeft;
      top -= held.scrollTop;
      if (held === against) break;
    }
    at = against;
  }
  if (at !== within) return undefined;
  return { left, top, width: el.offsetWidth, height: el.offsetHeight };
}

/**
 * The thing in `own` that `hit`, a thing in its copy `copy`, was copied from: the one in the same
 * place, if it is still the same kind of thing with the same marks on it. The original may have
 * been given new parts since the copy was taken (a commit's name turned into a link, without a
 * letter of its text changing); a place that no longer holds the same thing pairs with nothing,
 * so a press is never passed to a neighbour.
 */
export function pairedWith(copy: Element, hit: Element, own: Element): Element | undefined {
  const path: number[] = [];
  for (let at: Element | null = hit; at && at !== copy; at = at.parentElement) {
    if (!at.parentElement) return undefined;
    path.unshift([...at.parentElement.children].indexOf(at));
  }
  let found: Element | undefined = own;
  for (const nth of path) found = found?.children[nth];
  if (!found || found.tagName !== hit.tagName) return undefined;
  const marks = (el: Element) =>
    el
      .getAttributeNames()
      .sort()
      .map((name) => `${name}=${el.getAttribute(name)}`)
      .join('\n');
  return marks(found) === marks(hit) ? found : undefined;
}

/** How many parts `el` is made of: a change in it is a change in its shape, whatever its text. */
export const shapeOf = (el: Element) => el.getElementsByTagName('*').length;
