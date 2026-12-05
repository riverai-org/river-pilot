import { expect, it } from 'vitest';
import {
  clamp,
  fit,
  MAX_SCALE,
  MIN_SCALE,
  notched,
  panBy,
  scaleLimits,
  zoomAt,
} from '../src/zoomPan';

const viewport = { width: 1000, height: 600 };

it('fits a small diagram larger and a large one smaller, centered', () => {
  const small = fit(viewport, { width: 500, height: 100 });
  expect(small.scale).toBe(2);
  expect(small.x).toBe(0);
  expect(small.y).toBe((600 - 200) / 2);

  const large = fit(viewport, { width: 2000, height: 3000 });
  expect(large.scale).toBe(0.2);
  expect(large.x).toBe((1000 - 400) / 2);
  expect(large.y).toBe(0);
});

it('keeps the point under the cursor fixed while zooming', () => {
  const natural = { width: 2000, height: 1200 };
  const view = { scale: 1, x: -300, y: -200 };
  const point = { x: 400, y: 250 };
  const imageX = (point.x - view.x) / view.scale;
  const imageY = (point.y - view.y) / view.scale;
  const zoomed = zoomAt(view, 1.5, point, viewport, natural);
  expect(zoomed.scale).toBe(1.5);
  expect((point.x - zoomed.x) / zoomed.scale).toBeCloseTo(imageX);
  expect((point.y - zoomed.y) / zoomed.scale).toBeCloseTo(imageY);
});

it('limits zoom to the smaller of fit and 25%, and the larger of fit and 800%', () => {
  const natural = { width: 500, height: 300 };
  expect(scaleLimits(viewport, natural)).toEqual({ min: MIN_SCALE, max: MAX_SCALE });
  const center = { x: 500, y: 300 };
  expect(zoomAt(fit(viewport, natural), 100, center, viewport, natural).scale).toBe(MAX_SCALE);
  expect(zoomAt(fit(viewport, natural), 0.01, center, viewport, natural).scale).toBe(MIN_SCALE);

  const huge = { width: 20_000, height: 100 };
  expect(scaleLimits(viewport, huge).min).toBe(0.05);
  const tiny = { width: 10, height: 6 };
  expect(scaleLimits(viewport, tiny).max).toBe(100);
});

it('centers an axis that fits and stops panning at the edges of one that does not', () => {
  const natural = { width: 2000, height: 300 };
  const view = { scale: 1, x: 0, y: 0 };
  const left = panBy(view, 500, 80, viewport, natural);
  expect(left.x).toBe(0);
  expect(left.y).toBe(150);
  const right = panBy(view, -5000, 0, viewport, natural);
  expect(right.x).toBe(1000 - 2000);
  expect(clamp({ scale: 1, x: -400, y: 0 }, viewport, natural).x).toBe(-400);
});

it('fits no larger than the limit it is given, and smaller when the viewport needs it', () => {
  // A picture is fitted to at most its own size.
  expect(fit(viewport, { width: 500, height: 100 }, 1)).toEqual({ scale: 1, x: 250, y: 250 });
  expect(fit(viewport, { width: 2000, height: 3000 }, 1)).toEqual({ scale: 0.2, x: 300, y: 0 });
});

it('tells a turn of a mouse wheel from a two-finger scroll', () => {
  const event = (deltaY: number, deltaX = 0, deltaMode = 0) => ({ deltaX, deltaY, deltaMode });
  // What WKWebView reports for a wheel: whole notches of a tenth of a 40-pixel
  // line in 16.16 fixed point. Here 1, 3, 12 and 13 of them.
  for (const deltaY of [4.000244140625, -12.000732421875, 48.0029296875, -52.003173828125])
    expect(notched(event(deltaY)), String(deltaY)).toBe(true);
  // Lines and pages come only from a wheel.
  expect(notched(event(3, 0, 1))).toBe(true);
  expect(notched(event(-1, 0, 2))).toBe(true);

  // A trackpad counts whole pixels, on either axis or both.
  for (const deltaY of [1, -7, 40, -120, 0])
    expect(notched(event(deltaY)), String(deltaY)).toBe(false);
  expect(notched(event(7, -3))).toBe(false);
  // Shift turns a wheel sideways: that pans.
  expect(notched(event(0, 4.000244140625))).toBe(false);
  expect(notched(event(4.000244140625, 4.000244140625))).toBe(false);
  // Fractions that are no count of notches: part pixels, and pixels scaled by a zoom.
  for (const deltaY of [2.5, -0.5, 1.25, 3.75, 7 / 1.1, 4.0002, 11.99951171875])
    expect(notched(event(deltaY)), String(deltaY)).toBe(false);
});
