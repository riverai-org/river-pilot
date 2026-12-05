import { readFileSync } from 'node:fs';
import { describe, expect, test } from 'vitest';
import { contrast, rgb, TEXT_CONTRAST } from '../src/themeContrast';

/**
 * Clearwater draws a warp as a wash of its colour, its name tinted toward it
 * and its threads in the theme's own text colours (`themes.css`). Those inks
 * and grounds are mixed in the stylesheet, not set as variables, so
 * theme-contrast.test.ts does not see them: this resolves the mixtures for
 * every built-in warp colour and holds the text on the wash, a hovered row
 * and the selected row to 4.5:1.
 */

/** `--name: value` pairs of the block whose first selector is exactly `selector`. */
function block(css: string, selector: string): Record<string, string> {
  const start = css.indexOf(`\n${selector},\n`);
  if (start < 0) throw new Error(`no block for ${selector}`);
  const body = css.slice(start, css.indexOf('\n}', start));
  return Object.fromEntries(
    [...body.matchAll(/^\s*--([\w-]+):\s*([^;]+);/gm)].map((match) => [match[1], match[2]]),
  );
}

/** The `color-mix(in oklab, …)` shares a Clearwater rule uses, read from the rule itself. */
function share(css: string, pattern: RegExp): number {
  const found = pattern.exec(css);
  if (!found) throw new Error(`no ${pattern} in themes.css`);
  return Number(found[1]) / 100;
}

type Lab = [number, number, number];

const toLinear = (channel: number) =>
  channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
const toGamma = (channel: number) =>
  channel <= 0.0031308 ? 12.92 * channel : 1.055 * Math.max(channel, 0) ** (1 / 2.4) - 0.055;

/** sRGB (shares of one) to OKLab, Björn Ottosson's matrices. */
function oklab([r, g, b]: number[]): Lab {
  const [lr, lg, lb] = [r, g, b].map(toLinear);
  const l = Math.cbrt(0.4122214708 * lr + 0.5363325363 * lg + 0.0514459929 * lb);
  const m = Math.cbrt(0.2119034982 * lr + 0.6806995451 * lg + 0.1073969566 * lb);
  const s = Math.cbrt(0.0883024619 * lr + 0.2817188376 * lg + 0.6299787005 * lb);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
}

/** OKLab to sRGB (shares of one), clipped to what sRGB shows. */
function srgb([lightness, a, b]: Lab): number[] {
  const l = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (lightness - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ].map((linear) => Math.min(1, Math.max(0, toGamma(linear))));
}

/** A colour as `style.css` and `themes.css` write it: hex, or `oklch(L C H)`. */
function lab(text: string): Lab {
  const found = /^oklch\(\s*([\d.]+)\s+([\d.]+)\s+([\d.]+)\s*\)$/.exec(text);
  if (!found) return oklab(rgb(text).map((channel) => channel / 255));
  const [lightness, chroma, hue] = found.slice(1).map(Number);
  const angle = (hue * Math.PI) / 180;
  return [lightness, chroma * Math.cos(angle), chroma * Math.sin(angle)];
}

/** `color-mix(in oklab, a share, b)`. */
const mix = (a: Lab, part: number, b: Lab): Lab =>
  a.map((value, at) => value * part + b[at] * (1 - part)) as Lab;

/** `color-mix(in oklab, warp share, transparent)` painted over `ground`. */
const over = (warp: Lab, part: number, ground: Lab) => {
  const [top, bottom] = [srgb(warp), srgb(ground)];
  return top.map((channel, at) => channel * part + bottom[at] * (1 - part));
};

const bytes = (color: number[]) => color.map((channel) => channel * 255);

const base = `\n${readFileSync(new URL('../src/style.css', import.meta.url), 'utf8')}`;
const themes = readFileSync(new URL('../src/themes.css', import.meta.url), 'utf8');
const shares = {
  fill: share(themes, /--warp-fill: color-mix\(in oklab, var\(--warp\) (\d+)%, var\(--canvas\)\)/),
  ink: share(themes, /--warp-ink: color-mix\(in oklab, var\(--warp\) (\d+)%, var\(--text\)\)/),
  muted: share(
    themes,
    /--warp-ink-muted: color-mix\(in oklab, var\(--warp-ink\) (\d+)%, var\(--warp-fill\)\)/,
  ),
  idle: share(
    themes,
    /color: var\(--thread-name-color, color-mix\(in srgb, var\(--text\) (\d+)%, var\(--warp-fill\)\)\)/,
  ),
  hover: share(
    themes,
    /\.warp \.thread-row:not\(\.selected\):is\(:hover, :focus-within\) \{\s*background: color-mix\(in oklab, var\(--warp\) (\d+)%, transparent\)/,
  ),
  selected: share(
    themes,
    /\.warp \.thread-row\.selected \{\s*background: color-mix\(in oklab, var\(--warp\) (\d+)%, transparent\)/,
  ),
};

const modes = {
  light: {
    ...block(base, ':root'),
    ...block(`\n${themes}`, ":root[data-palette='clearwater']"),
  },
  dark: {
    ...block(base, ':root'),
    ...block(base, ":root[data-theme='dark']"),
    ...block(`\n${themes}`, ":root[data-palette='clearwater']"),
    ...block(`\n${themes}`, ":root[data-palette='clearwater'][data-theme='dark']"),
  },
};

describe.each(Object.entries(modes))('Clearwater warps in %s', (_mode, values) => {
  const warps = Object.keys(values).filter((name) => /^warp-\d+$/.test(name));

  test('it has the built-in warp colours to measure', () => {
    expect(warps.length).toBeGreaterThan(8);
  });

  test('every warp text is readable on the wash, a hovered row and the selected row', () => {
    const faint: string[] = [];
    for (const name of warps) {
      const warp = lab(values[name]);
      const fill = mix(warp, shares.fill, lab(values.canvas));
      const text = lab(values.text);
      const ink = mix(warp, shares.ink, text);
      const grounds = {
        wash: srgb(fill),
        hover: over(warp, shares.hover, fill),
        selected: over(warp, shares.selected, fill),
      };
      for (const [inkName, color] of [
        ['ink', srgb(ink)],
        ['muted ink', srgb(mix(ink, shares.muted, fill))],
        ['text', srgb(text)],
        ['muted text', srgb(lab(values.muted))],
        ['an idle thread', over(text, shares.idle, fill)],
      ] as const)
        for (const [ground, paint] of Object.entries(grounds)) {
          const ratio = contrast(bytes(color), bytes(paint));
          if (ratio < TEXT_CONTRAST)
            faint.push(`${name} ${inkName} on the ${ground}: ${ratio.toFixed(2)}`);
        }
    }
    expect(faint).toEqual([]);
  });
});
