import type { CSSProperties } from 'react';
import type { Thread, Warp } from './types';

type Supports = (property: string, value: string) => boolean;

const browserSupports: Supports = (property, value) =>
  typeof CSS === 'undefined' || typeof CSS.supports !== 'function' || CSS.supports(property, value);

const COLORS = [
  ['nameColor', '--warp-name-color'],
  ['threadColor', '--warp-thread-color'],
  ['background', '--warp-background'],
  ['outline', '--warp-outline'],
] as const;

const FONTS = [
  ['nameFont', '--warp-name-font'],
  ['threadFont', '--warp-thread-font'],
] as const;

const SIZES = [
  ['nameSize', '--warp-name-size'],
  ['threadSize', '--warp-thread-size'],
] as const;

/**
 * The custom properties a warp's sidebar section sets. `--warp` is the accent;
 * the rest exist only when styled, so `style.css` falls back to the theme.
 * Values the browser cannot parse are dropped rather than breaking the frame.
 */
export function warpStyleProperties(warp: Warp, supports: Supports = browserSupports) {
  const style = warp.style ?? {};
  const properties: Record<string, string> = { '--warp': warpAccent(warp, supports) };
  for (const [key, property] of COLORS) setColor(properties, property, style[key], supports);
  for (const [key, property] of FONTS) setFont(properties, property, style[key], supports);
  for (const [key, property] of SIZES) setSize(properties, property, style[key]);
  return properties as CSSProperties;
}

/**
 * A thread row's custom properties, which take precedence over its warp's
 * thread style. `warp` is given for compact rows, which render outside their
 * warp's section and so carry its thread defaults themselves. Undefined when
 * nothing applies, so unstyled rows render no style attribute.
 */
export function threadStyleProperties(
  thread: Thread,
  warp?: Warp,
  supports: Supports = browserSupports,
) {
  const style = thread.style ?? {};
  const properties: Record<string, string> = {};
  setColor(properties, '--warp-thread-color', warp?.style?.threadColor, supports);
  setFont(properties, '--warp-thread-font', warp?.style?.threadFont, supports);
  setSize(properties, '--warp-thread-size', warp?.style?.threadSize);
  setColor(properties, '--thread-name-color', style.color, supports);
  setFont(properties, '--thread-name-font', style.font, supports);
  setSize(properties, '--thread-name-size', style.size);
  setColor(properties, '--thread-background', style.background, supports);
  return Object.keys(properties).length ? (properties as CSSProperties) : undefined;
}

function setColor(
  properties: Record<string, string>,
  property: string,
  value: string | undefined,
  supports: Supports,
) {
  if (value && supports('color', value)) properties[property] = value;
}

function setFont(
  properties: Record<string, string>,
  property: string,
  value: string | undefined,
  supports: Supports,
) {
  if (value && supports('font-family', value)) properties[property] = value;
}

function setSize(properties: Record<string, string>, property: string, value: number | undefined) {
  if (typeof value === 'number' && Number.isFinite(value) && value >= 8 && value <= 32)
    properties[property] = `${value}px`;
}

/** The warp's accent: its styled accent, or its palette color. */
export function warpAccent(warp: Warp, supports: Supports = browserSupports) {
  const accent = warp.style?.accent;
  return accent && supports('color', accent) ? accent : `var(--warp-${warp.color})`;
}
