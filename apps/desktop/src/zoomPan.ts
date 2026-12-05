/** Pure view math for a zoomable image: no DOM access, so it is tested directly. */

export interface Size {
  width: number;
  height: number;
}

export interface Point {
  x: number;
  y: number;
}

/** `scale` is relative to the natural size; `(x, y)` places the image's top-left corner in the viewport. */
export interface View {
  scale: number;
  x: number;
  y: number;
}

/** The largest zoom, relative to the natural size, unless fitting needs more. */
export const MAX_SCALE = 8;
/** The smallest zoom, relative to the natural size, unless fitting needs less. */
export const MIN_SCALE = 0.25;

export function fitScale(viewport: Size, natural: Size) {
  return Math.min(viewport.width / natural.width, viewport.height / natural.height);
}

export function scaleLimits(viewport: Size, natural: Size) {
  const fit = fitScale(viewport, natural);
  return { min: Math.min(fit, MIN_SCALE), max: Math.max(fit, MAX_SCALE) };
}

/**
 * The whole image, centered, as large as the viewport allows and no larger
 * than `most` times its natural size.
 */
export function fit(viewport: Size, natural: Size, most = Infinity): View {
  const scale = Math.min(fitScale(viewport, natural), most);
  return clamp({ scale, x: 0, y: 0 }, viewport, natural);
}

/**
 * Keeps the scale within its limits and the image in view: on each axis an
 * image smaller than the viewport is centered, and a larger one never shows
 * empty space past its edge.
 */
export function clamp(view: View, viewport: Size, natural: Size): View {
  const { min, max } = scaleLimits(viewport, natural);
  const scale = Math.min(max, Math.max(min, view.scale));
  const axis = (position: number, room: number, size: number) =>
    size <= room ? (room - size) / 2 : Math.min(0, Math.max(room - size, position));
  return {
    scale,
    x: axis(view.x, viewport.width, natural.width * scale),
    y: axis(view.y, viewport.height, natural.height * scale),
  };
}

/** Zooms to `scale` and keeps the image point under `point` where it is. */
export function zoomAt(
  view: View,
  scale: number,
  point: Point,
  viewport: Size,
  natural: Size,
): View {
  const { min, max } = scaleLimits(viewport, natural);
  const next = Math.min(max, Math.max(min, scale));
  const ratio = next / view.scale;
  return clamp(
    {
      scale: next,
      x: point.x - (point.x - view.x) * ratio,
      y: point.y - (point.y - view.y) * ratio,
    },
    viewport,
    natural,
  );
}

/** Moves the image by `(dx, dy)` viewport pixels. */
export function panBy(view: View, dx: number, dy: number, viewport: Size, natural: Size): View {
  return clamp({ ...view, x: view.x + dx, y: view.y + dy }, viewport, natural);
}

/**
 * One slow notch of a mouse wheel on a Mac, in pixels as WebKit and Chromium
 * report it: a tenth of a 40-pixel line, held in 16.16 fixed point.
 */
const NOTCH = (40 * 6554) / 65536;

/**
 * Whether a wheel event is a turn of a notched mouse wheel, which zooms, and
 * not a two-finger scroll, which pans. The event does not name its device, so
 * this reads how macOS counts each. A trackpad or a Magic Mouse scrolls by
 * whole pixels, on both axes. A wheel turns on one axis by whole notches of
 * 4.000244140625 pixels, more of them per event the faster it turns. A wheel
 * that counts in lines or pages is one too.
 *
 * Anything else is taken for a scroll, which Ctrl or Cmd turns into a zoom: a
 * wheel that an app smooths into pixels, and one that reports whole lines as
 * pixels, as under WebKitGTK. Mistaking a wheel for a scroll only pans;
 * mistaking a scroll for a wheel would zoom under two fingers, so the test is
 * exact.
 */
export function notched(event: { deltaX: number; deltaY: number; deltaMode: number }) {
  if (event.deltaX !== 0 || event.deltaY === 0) return false;
  return event.deltaMode !== 0 || Number.isInteger(event.deltaY / NOTCH);
}
