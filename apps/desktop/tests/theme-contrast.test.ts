import { readFileSync } from 'node:fs';
import { describe, expect, test } from 'vitest';
import { palettes } from '../src/colorTheme';
import { contrast, faintControls, rgb, TEXT_CONTRAST, unreadableText } from '../src/themeContrast';

/** `--name: value` pairs of the block for the window, whose first selector is exactly `selector`. */
function block(css: string, selector: string): Record<string, string> {
  // Each block goes on to name the theme swatch, which wears the same values.
  const start = css.indexOf(`\n${selector},\n`);
  if (start < 0) throw new Error(`no block for ${selector}`);
  const body = css.slice(start, css.indexOf('\n}', start));
  return Object.fromEntries(
    [...body.matchAll(/^\s*--([\w-]+):\s*([^;]+);/gm)].map((match) => [match[1], match[2]]),
  );
}

const base = `\n${readFileSync(new URL('../src/style.css', import.meta.url), 'utf8')}`;
const themes = `\n${readFileSync(new URL('../src/themes.css', import.meta.url), 'utf8')}`;
describe.each(palettes.filter(({ id }) => id !== 'river-pilot'))('$name', ({ id }) => {
  const light = block(themes, `:root[data-palette='${id}']`);
  const dark = block(themes, `:root[data-palette='${id}'][data-theme='dark']`);

  test('its dark sets everything its light sets', () => {
    expect(Object.keys(light).filter((name) => !(name in dark))).toEqual([]);
  });

  test.each([
    ['light', { ...block(base, ':root'), ...light }],
    // As the cascade resolves it: the theme's light block follows style.css's dark one.
    [
      'dark',
      { ...block(base, ':root'), ...block(base, ":root[data-theme='dark']"), ...light, ...dark },
    ],
  ] as const)('every text pair the window draws is readable in %s', (mode, values) => {
    expect(unreadableText(values, mode)).toEqual([]);
  });
});

// River Pilot too: its values are style.css's own, and a button's edge is drawn from them.
describe.each(palettes)('$name controls', ({ id }) => {
  const own = (selector: string) => (id === 'river-pilot' ? {} : block(themes, selector));
  const light = { ...block(base, ':root'), ...own(`:root[data-palette='${id}']`) };
  const dark = {
    ...light,
    ...block(base, ":root[data-theme='dark']"),
    ...own(`:root[data-palette='${id}']`),
    ...own(`:root[data-palette='${id}'][data-theme='dark']`),
  };

  test.each([
    ['light', light],
    ['dark', dark],
  ])('the edge of a button or a field stands out from what it sits on in %s', (_mode, values) => {
    expect(faintControls(values)).toEqual([]);
  });

  // `--brief` is style.css's own and no theme sets it, so every theme draws it over its own grounds.
  test.each([
    ['light', light],
    ['dark', dark],
  ])('brief text is readable on every ground in %s', (_mode, values) => {
    const faint = ['canvas', 'sidebar', 'panel', 'surface'].filter(
      (ground) => contrast(rgb(values.brief), rgb(values[ground])) < TEXT_CONTRAST,
    );
    expect(faint).toEqual([]);
  });
});
